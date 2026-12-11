use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::future::try_join_all;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use storydiff_core::{
    CaptureError, CapturePhase, MAX_PIXELS, MediaType, NavKind, Rect, RunDefaults, SnapshotSpec,
    StoryEntry, StoryId, Viewport,
};
use thiserror::Error;
use url::Url;

use crate::browser::Browser;
use crate::cdp::{Cdp, CdpError, CdpSession, PageFault, exception_text};
use crate::params::{StoryMeta, StoryPlan, resolve_plan};
use crate::{AGENT_JS, CaptureInfraError};

/// Chromium cannot encode screenshots taller or wider than this many device pixels.
const MAX_CAPTURE_PX: u32 = 16_384;
const BOOT_TIMEOUT: Duration = Duration::from_secs(30);
const META_TIMEOUT: Duration = Duration::from_secs(30);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(60);
/// The agent reports its own timeout with a precise phase; this grace lets that reply arrive
/// before the Rust-side deadline cuts the call off.
const AGENT_REPLY_GRACE: Duration = Duration::from_secs(2);
const NETWORK_IDLE_CAP: Duration = Duration::from_secs(5);

/// Why a capture call failed: the snapshot itself, or something that must stop the whole run.
#[derive(Debug, Error)]
pub enum ShootError {
    #[error("{:?} failed during {:?}: {}", .0.nav, .0.phase, .0.message)]
    Snapshot(CaptureError),
    #[error(transparent)]
    Infra(#[from] CaptureInfraError),
}

/// One captured PNG and what the page reported about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shot {
    pub png: Vec<u8>,
    pub ignore_rects: Vec<Rect>,
    pub nav: NavKind,
    pub truncated: bool,
    pub capture_ms: u32,
}

/// Captures stories in a hot tab that lives in its own browser context.
///
/// The tab is replaced every `recycle_every` stories and after any capture error.
pub struct Worker {
    cdp: Cdp,
    base_url: Url,
    user_agent: Option<String>,
    recycle_every: u32,
    index_invalidated: Arc<AtomicBool>,
    tab: Option<Tab>,
    stories_on_tab: u32,
    last_story: Option<StoryId>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("base_url", &self.base_url.as_str())
            .field("stories_on_tab", &self.stories_on_tab)
            .finish_non_exhaustive()
    }
}

impl Worker {
    pub fn new(browser: &Browser, base_url: Url, recycle_every: u32) -> Self {
        Self {
            cdp: browser.cdp().clone(),
            base_url,
            user_agent: browser.user_agent_override(browser.options().is_chromatic_ua),
            recycle_every: recycle_every.max(1),
            index_invalidated: browser.invalidation_flag(),
            tab: None,
            stories_on_tab: 0,
            last_story: None,
        }
    }

    fn latch_failure(&self, failure: Failure) -> ShootError {
        if matches!(failure, Failure::IndexInvalidated) {
            self.index_invalidated.store(true, Ordering::Relaxed);
        }
        failure.at(NavKind::Hot)
    }

    /// Reads the story's merged parameters in the hot tab and resolves its snapshot specs.
    pub async fn plan_story(
        &mut self,
        story: &StoryEntry,
        defaults: &RunDefaults,
    ) -> Result<StoryPlan, ShootError> {
        if self.index_invalidated.load(Ordering::Relaxed) {
            return Err(ShootError::Infra(CaptureInfraError::IndexInvalidated));
        }
        let call = format!("loadStoryMeta({})", json!(story.id.as_str()));
        let meta = async {
            let tab = self.hot_tab().await?;
            call_agent::<StoryMeta>(&tab.session, &call, META_TIMEOUT, CapturePhase::Render).await
        }
        .await;
        match meta {
            Ok(meta) => Ok(resolve_plan(story, defaults, &meta)),
            Err(failure) => {
                self.recycle();
                Err(self.latch_failure(failure))
            }
        }
    }

    /// Captures in the reused tab by switching stories over Storybook's channel.
    pub async fn shoot_hot(&mut self, spec: &SnapshotSpec) -> Result<Shot, ShootError> {
        if self.index_invalidated.load(Ordering::Relaxed) {
            return Err(ShootError::Infra(CaptureInfraError::IndexInvalidated));
        }
        let started = Instant::now();
        let new_story = self.last_story.as_ref() != Some(&spec.story.id);
        if new_story && self.stories_on_tab >= self.recycle_every {
            if let Some(tab) = &self.tab {
                if matches!(
                    check_index_valid(&tab.session).await,
                    Err(Failure::IndexInvalidated)
                ) {
                    self.index_invalidated.store(true, Ordering::Relaxed);
                    self.recycle();
                    return Err(ShootError::Infra(CaptureInfraError::IndexInvalidated));
                }
            }
            self.recycle();
        }
        let result = async {
            let tab = self.hot_tab().await?;
            emulate(&tab.session, spec).await?;
            tab.session.clear_exceptions();
            capture(&tab.session, spec).await
        }
        .await;
        match result {
            Ok(frame) => {
                if new_story {
                    self.stories_on_tab += 1;
                    self.last_story = Some(spec.story.id.clone());
                }
                Ok(frame.into_shot(NavKind::Hot, started))
            }
            Err(failure) => {
                self.recycle();
                Err(self.latch_failure(failure))
            }
        }
    }

    /// Captures in a brand-new browser context that loads the story URL directly.
    pub async fn shoot_cold(
        browser: &Browser,
        base_url: &Url,
        spec: &SnapshotSpec,
        is_chromatic_ua: bool,
    ) -> Result<Shot, ShootError> {
        if browser.is_index_invalidated() {
            return Err(ShootError::Infra(CaptureInfraError::IndexInvalidated));
        }
        let started = Instant::now();
        let flag = browser.invalidation_flag();
        let fail = |f: Failure| {
            if matches!(f, Failure::IndexInvalidated) {
                flag.store(true, Ordering::Relaxed);
            }
            f.at(NavKind::Cold)
        };
        let url =
            story_url(base_url, spec).map_err(|e| fail(Failure::new(CapturePhase::Navigate, e)))?;
        let user_agent = browser.user_agent_override(is_chromatic_ua);
        let tab = Tab::open(browser.cdp(), &url, user_agent.as_deref(), Some(spec))
            .await
            .map_err(&fail)?;
        capture(&tab.session, spec)
            .await
            .map(|frame| frame.into_shot(NavKind::Cold, started))
            .map_err(&fail)
    }

    async fn hot_tab(&mut self) -> Result<&Tab, Failure> {
        if self.tab.is_none() {
            let url = self
                .base_url
                .join("iframe.html")
                .map_err(|e| Failure::new(CapturePhase::Navigate, e))?;
            let tab = Tab::open(&self.cdp, &url, self.user_agent.as_deref(), None).await?;
            self.tab = Some(tab);
        }
        Ok(self.tab.as_ref().expect("tab was just opened"))
    }

    fn recycle(&mut self) {
        self.tab = None;
        self.stories_on_tab = 0;
        self.last_story = None;
    }
}

/// A page in its own browser context; dropping it disposes the context in the background.
struct Tab {
    cdp: Cdp,
    context_id: String,
    session: CdpSession,
}

impl Tab {
    async fn open(
        cdp: &Cdp,
        url: &Url,
        user_agent: Option<&str>,
        initial_emulation: Option<&SnapshotSpec>,
    ) -> Result<Self, Failure> {
        let browser = cdp_failure(CapturePhase::Browser);
        let context = cdp
            .send("Target.createBrowserContext", json!({}))
            .await
            .map_err(&browser)?;
        let context_id = string_field(&context, "browserContextId")?;
        let created = cdp
            .send(
                "Target.createTarget",
                json!({ "url": "about:blank", "browserContextId": context_id }),
            )
            .await;
        let attached = match created {
            Ok(target) => match string_field(&target, "targetId") {
                Ok(target_id) => cdp.attach(&target_id).await.map_err(&browser),
                Err(failure) => Err(failure),
            },
            Err(err) => Err(browser(err)),
        };
        let session = match attached {
            Ok(session) => session,
            Err(failure) => {
                dispose_context(cdp.clone(), context_id);
                return Err(failure);
            }
        };
        let tab = Self {
            cdp: cdp.clone(),
            context_id,
            session,
        };
        tab.boot(url, user_agent, initial_emulation).await?;
        Ok(tab)
    }

    async fn boot(
        &self,
        url: &Url,
        user_agent: Option<&str>,
        initial_emulation: Option<&SnapshotSpec>,
    ) -> Result<(), Failure> {
        let nav = cdp_failure(CapturePhase::Navigate);
        let session = &self.session;
        let mut setup = vec![
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({})),
            ("Inspector.enable", json!({})),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": AGENT_JS }),
            ),
        ];
        if let Some(user_agent) = user_agent {
            setup.push((
                "Emulation.setUserAgentOverride",
                json!({ "userAgent": user_agent }),
            ));
        }
        try_join_all(
            setup
                .into_iter()
                .map(|(method, params)| session.send(method, params)),
        )
        .await
        .map_err(&nav)?;
        if let Some(spec) = initial_emulation {
            emulate(session, spec).await?;
        }
        let navigated = session
            .send("Page.navigate", json!({ "url": url.as_str() }))
            .await
            .map_err(&nav)?;
        if let Some(error) = navigated["errorText"].as_str().filter(|e| !e.is_empty()) {
            return Err(Failure::new(
                CapturePhase::Navigate,
                format!("navigating to {url} failed: {error}"),
            ));
        }
        let deadline = Instant::now() + BOOT_TIMEOUT;
        wait_for_agent(session, deadline).await?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        call_agent::<Value>(
            session,
            &format!("waitReady({})", remaining.as_millis()),
            remaining + AGENT_REPLY_GRACE,
            CapturePhase::Navigate,
        )
        .await?;
        // Hot and cold tabs both boot Storybook; neither blames a story for boot-time errors.
        session.clear_exceptions();
        Ok(())
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        dispose_context(self.cdp.clone(), std::mem::take(&mut self.context_id));
    }
}

fn dispose_context(cdp: Cdp, context_id: String) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let disposed = cdp
            .send(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": context_id }),
            )
            .await;
        if let Err(err) = disposed {
            if !cdp.is_closed() {
                tracing::warn!(%err, context_id, "failed to dispose browser context");
            }
        }
    });
}

async fn wait_for_agent(session: &CdpSession, deadline: Instant) -> Result<(), Failure> {
    let probe = "location.href !== 'about:blank' && typeof window.__storydiff === 'object'";
    loop {
        if let Some(fault) = session.fault().filter(PageFault::is_fatal) {
            return Err(Failure::from_fault(&fault));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let ready = session
            .send_with_timeout(
                "Runtime.evaluate",
                json!({ "expression": probe, "returnByValue": true }),
                remaining.max(Duration::from_millis(100)),
            )
            .await
            .map(|r| r["result"]["value"].as_bool() == Some(true));
        match ready {
            Ok(true) => return Ok(()),
            Err(CdpError::Closed) => {
                return Err(Failure::new(CapturePhase::Browser, CdpError::Closed));
            }
            _ if Instant::now() >= deadline => {
                return Err(Failure::new(
                    CapturePhase::Navigate,
                    "page never loaded the storydiff agent",
                ));
            }
            _ => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

fn fits_capture(width: u64, height: u64) -> bool {
    let max = u64::from(MAX_CAPTURE_PX);
    (1..=max).contains(&width) && (1..=max).contains(&height) && width * height <= MAX_PIXELS
}

/// Refuses a viewport before Chromium allocates a surface for it.
fn check_viewport(viewport: Viewport) -> Result<(), Failure> {
    let dpr = viewport.dpr_f64();
    let width = (f64::from(viewport.width) * dpr).round() as u64;
    let height = (f64::from(viewport.height) * dpr).round() as u64;
    if fits_capture(width, height) {
        return Ok(());
    }
    Err(Failure::new(
        CapturePhase::Navigate,
        format!(
            "viewport {}x{} at {dpr}x is {width}x{height} device pixels; each side must be \
             1..={MAX_CAPTURE_PX} and the area at most {MAX_PIXELS}",
            viewport.width, viewport.height
        ),
    ))
}

async fn emulate(session: &CdpSession, spec: &SnapshotSpec) -> Result<(), Failure> {
    let nav = cdp_failure(CapturePhase::Navigate);
    let viewport = spec.mode.viewport;
    let media = spec.mode.media;
    check_viewport(viewport)?;
    session
        .send(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport.width,
                "height": viewport.height,
                "deviceScaleFactor": viewport.dpr_f64(),
                "mobile": false,
            }),
        )
        .await
        .map_err(&nav)?;
    session
        .send(
            "Emulation.setEmulatedMedia",
            json!({
                "media": match media.media { MediaType::Print => "print", MediaType::Screen => "" },
                "features": [
                    { "name": "forced-colors", "value": if media.forced_colors { "active" } else { "none" } },
                    { "name": "prefers-reduced-motion", "value": if media.prefers_reduced_motion { "reduce" } else { "no-preference" } },
                ],
            }),
        )
        .await
        .map_err(&nav)?;
    Ok(())
}

async fn capture(session: &CdpSession, spec: &SnapshotSpec) -> Result<Frame, Failure> {
    let timeout = Duration::from_millis(spec.capture.timeout_ms.into());
    let deadline = Instant::now() + timeout;
    let run = async {
        race_page_faults(
            session,
            call_agent_until::<Value>(session, "prepare", spec, deadline, CapturePhase::Render),
        )
        .await?;
        let idle_cap = deadline
            .saturating_duration_since(Instant::now())
            .min(NETWORK_IDLE_CAP);
        let idle = Duration::from_millis(spec.capture.network_idle_ms.into());
        if !session.wait_network_idle(idle, idle_cap).await {
            tracing::warn!(
                story = %spec.story.id,
                inflight = session.inflight_requests(),
                "network never went idle; capturing anyway"
            );
        }
        let measure: Measure = race_page_faults(
            session,
            call_agent_until(session, "settle", spec, deadline, CapturePhase::Settle),
        )
        .await?;
        if let Some(fault) = session.fault() {
            return Err(Failure::from_fault(&fault));
        }
        let frame = screenshot(session, spec, &measure).await?;
        check_index_valid(session).await?;
        Ok(frame)
    };
    tokio::time::timeout(timeout + AGENT_REPLY_GRACE + SCREENSHOT_TIMEOUT, run)
        .await
        .unwrap_or_else(|_| {
            Err(Failure::new(
                CapturePhase::Timeout,
                format!("capture exceeded {}ms", timeout.as_millis()),
            ))
        })
}

async fn screenshot(
    session: &CdpSession,
    spec: &SnapshotSpec,
    measure: &Measure,
) -> Result<Frame, Failure> {
    let geometry = Geometry::new(spec, measure);
    let (width, height) = (geometry.device_width(), geometry.device_height());
    if !fits_capture(width.into(), height.into()) {
        return Err(Failure::new(
            CapturePhase::Screenshot,
            format!("a {width}x{height} screenshot exceeds the {MAX_PIXELS} pixel limit"),
        ));
    }
    let mut params = json!({ "format": "png" });
    if geometry.beyond_viewport {
        params["captureBeyondViewport"] = Value::Bool(true);
        params["clip"] = json!({
            "x": 0, "y": 0,
            "width": geometry.css_width, "height": geometry.css_height,
            "scale": 1,
        });
    }
    let fail = cdp_failure(CapturePhase::Screenshot);
    let shot = session
        .send_with_timeout("Page.captureScreenshot", params, SCREENSHOT_TIMEOUT)
        .await
        .map_err(&fail)?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(shot["data"].as_str().unwrap_or_default())
        .map_err(|e| Failure::new(CapturePhase::Screenshot, e))?;
    if png.is_empty() {
        return Err(Failure::new(CapturePhase::Screenshot, "empty screenshot"));
    }
    Ok(Frame {
        png,
        ignore_rects: device_rects(&measure.ignore_rects, geometry.dpr, width, height),
        truncated: geometry.truncated,
    })
}

async fn race_page_faults<T>(
    session: &CdpSession,
    call: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    tokio::select! {
        result = call => result,
        fault = session.next_fault() => Err(Failure::from_fault(&fault)),
    }
}

#[derive(Deserialize)]
struct AgentReply {
    ok: bool,
    #[serde(default)]
    value: Value,
    phase: Option<String>,
    message: Option<String>,
}

/// Runs `prepare` or `settle` with whatever is left of the capture's shared deadline.
async fn call_agent_until<T: DeserializeOwned>(
    session: &CdpSession,
    method: &str,
    spec: &SnapshotSpec,
    deadline: Instant,
    phase: CapturePhase,
) -> Result<T, Failure> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let args = agent_args(spec, millis_u32(remaining));
    call_agent(
        session,
        &format!("{method}({args})"),
        remaining + AGENT_REPLY_GRACE,
        phase,
    )
    .await
}

async fn check_index_valid(session: &CdpSession) -> Result<(), Failure> {
    call_agent::<bool>(
        session,
        "checkIndexValid()",
        AGENT_REPLY_GRACE,
        CapturePhase::Render,
    )
    .await
    .map(|_| ())
}

async fn call_agent<T: DeserializeOwned>(
    session: &CdpSession,
    call: &str,
    timeout: Duration,
    phase: CapturePhase,
) -> Result<T, Failure> {
    let response = session
        .send_with_timeout(
            "Runtime.evaluate",
            json!({
                "expression": format!("window.__storydiff.{call}"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            timeout,
        )
        .await
        .map_err(cdp_failure(phase))?;
    if let Some(details) = response.get("exceptionDetails") {
        let text = exception_text(details).unwrap_or("agent call threw");
        return Err(Failure::new(phase, text));
    }
    let reply: AgentReply = serde_json::from_value(response["result"]["value"].clone())
        .map_err(|e| Failure::new(phase, format!("malformed agent reply: {e}")))?;
    if !reply.ok {
        return Err(match reply.phase.as_deref() {
            Some("index_invalidated") => Failure::IndexInvalidated,
            agent => Failure::new(
                agent.map_or(phase, agent_phase),
                reply.message.unwrap_or_else(|| "agent call failed".into()),
            ),
        });
    }
    serde_json::from_value(reply.value)
        .map_err(|e| Failure::new(phase, format!("malformed agent value: {e}")))
}

fn agent_phase(name: &str) -> CapturePhase {
    match name {
        "navigate" => CapturePhase::Navigate,
        "play" => CapturePhase::Play,
        "settle" => CapturePhase::Settle,
        "timeout" => CapturePhase::Timeout,
        _ => CapturePhase::Render,
    }
}

fn millis_u32(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

fn agent_args(spec: &SnapshotSpec, timeout_ms: u32) -> Value {
    json!({
        "storyId": spec.story.id.as_str(),
        "globals": spec.mode.globals,
        "timeoutMs": timeout_ms,
        "delayMs": spec.capture.delay_ms,
        "pauseAnimationAtEnd": spec.capture.pause_animation_at_end,
        "waitForAriaBusy": spec.capture.wait_for_aria_busy,
        "ignoreSelectors": spec.capture.ignore_selectors,
    })
}

/// Cold URL for a story: direct `?id=` when there are no mode globals, or bare `iframe.html`
/// when mode globals must be applied over the channel first so `play()` runs only once.
fn story_url(base: &Url, spec: &SnapshotSpec) -> Result<Url, url::ParseError> {
    let mut url = base.join("iframe.html")?;
    if spec.mode.globals.is_empty() {
        url.query_pairs_mut()
            .append_pair("id", spec.story.id.as_str())
            .append_pair("viewMode", "story");
    }
    Ok(url)
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct CssRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Measure {
    scroll_width: f64,
    scroll_height: f64,
    dpr: f64,
    ignore_rects: Vec<CssRect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    css_width: u32,
    css_height: u32,
    dpr: f64,
    beyond_viewport: bool,
    truncated: bool,
}

impl Geometry {
    fn new(spec: &SnapshotSpec, measure: &Measure) -> Self {
        let viewport = spec.mode.viewport;
        let configured_dpr = viewport.dpr_f64();
        let dpr = if measure.dpr.is_finite() {
            configured_dpr.max(measure.dpr)
        } else {
            configured_dpr
        };
        if spec.capture.crop_to_viewport {
            return Self {
                css_width: viewport.width,
                css_height: viewport.height,
                dpr,
                beyond_viewport: false,
                truncated: false,
            };
        }
        let css_limit = |device_px: u64| (device_px as f64 / dpr).floor() as u32;
        let full_width = viewport.width.max(measure.scroll_width.ceil() as u32);
        let full_height = viewport.height.max(measure.scroll_height.ceil() as u32);
        let css_width = full_width.min(css_limit(MAX_CAPTURE_PX.into()));
        let device_width = (f64::from(css_width) * dpr).round().max(1.0) as u64;
        let max_device_height = u64::from(MAX_CAPTURE_PX).min(MAX_PIXELS / device_width);
        let css_height = full_height.min(css_limit(max_device_height));
        Self {
            css_width,
            css_height,
            dpr,
            beyond_viewport: css_width != viewport.width || css_height != viewport.height,
            truncated: full_width > css_width || full_height > css_height,
        }
    }

    fn device_width(&self) -> u32 {
        (f64::from(self.css_width) * self.dpr).round() as u32
    }

    fn device_height(&self) -> u32 {
        (f64::from(self.css_height) * self.dpr).round() as u32
    }
}

fn device_rects(rects: &[CssRect], dpr: f64, width: u32, height: u32) -> Vec<Rect> {
    let mut seen = HashSet::new();
    rects
        .iter()
        .filter_map(|r| {
            let x0 = (r.x * dpr).floor().clamp(0.0, f64::from(width));
            let y0 = (r.y * dpr).floor().clamp(0.0, f64::from(height));
            let x1 = ((r.x + r.width) * dpr).ceil().clamp(0.0, f64::from(width));
            let y1 = ((r.y + r.height) * dpr)
                .ceil()
                .clamp(0.0, f64::from(height));
            (x1 > x0 && y1 > y0).then_some(Rect {
                x: x0 as u32,
                y: y0 as u32,
                width: (x1 - x0) as u32,
                height: (y1 - y0) as u32,
            })
        })
        .filter(|rect| seen.insert(*rect))
        .collect()
}

struct Frame {
    png: Vec<u8>,
    ignore_rects: Vec<Rect>,
    truncated: bool,
}

impl Frame {
    fn into_shot(self, nav: NavKind, started: Instant) -> Shot {
        Shot {
            png: self.png,
            ignore_rects: self.ignore_rects,
            nav,
            truncated: self.truncated,
            capture_ms: millis_u32(started.elapsed()),
        }
    }
}

#[derive(Debug)]
enum Failure {
    Snapshot {
        phase: CapturePhase,
        message: String,
    },
    IndexInvalidated,
}

impl Failure {
    fn new(phase: CapturePhase, message: impl ToString) -> Self {
        Self::Snapshot {
            phase,
            message: message.to_string(),
        }
    }

    fn from_fault(fault: &PageFault) -> Self {
        let phase = match fault {
            PageFault::Exception(_) => CapturePhase::Render,
            PageFault::Crashed | PageFault::Detached => CapturePhase::Browser,
        };
        Self::new(phase, fault)
    }

    fn at(self, nav: NavKind) -> ShootError {
        match self {
            Self::Snapshot { phase, message } => ShootError::Snapshot(CaptureError {
                phase,
                nav,
                message,
            }),
            Self::IndexInvalidated => ShootError::Infra(CaptureInfraError::IndexInvalidated),
        }
    }
}

fn cdp_failure(phase: CapturePhase) -> impl Fn(CdpError) -> Failure {
    move |err| {
        let phase = match err {
            CdpError::Closed | CdpError::Connect(_) => CapturePhase::Browser,
            CdpError::Timeout { .. } => CapturePhase::Timeout,
            _ => phase,
        };
        Failure::new(phase, err)
    }
}

fn string_field(value: &Value, key: &str) -> Result<String, Failure> {
    value[key].as_str().map(str::to_owned).ok_or_else(|| {
        Failure::new(
            CapturePhase::Browser,
            format!("CDP response is missing {key}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use storydiff_core::{CaptureOptions, DiffOptions, Mode};

    use super::*;

    fn spec(globals: BTreeMap<String, Value>, crop: bool, viewport: Viewport) -> SnapshotSpec {
        SnapshotSpec {
            story: StoryEntry {
                id: "forms-button--primary".parse().unwrap(),
                title: "Forms/Button".into(),
                name: "Primary".into(),
                import_path: "./Button.stories.ts".into(),
                tags: vec![],
            },
            mode: Mode {
                name: Default::default(),
                viewport,
                globals,
                media: Default::default(),
            },
            browser: Default::default(),
            capture: CaptureOptions {
                crop_to_viewport: crop,
                ..Default::default()
            },
            diff: DiffOptions::default(),
        }
    }

    fn measure(width: f64, height: f64, dpr: f64) -> Measure {
        Measure {
            scroll_width: width,
            scroll_height: height,
            dpr,
            ignore_rects: vec![],
        }
    }

    #[test]
    fn story_url_omits_id_when_mode_globals_must_apply_before_mount() {
        let base = Url::parse("http://127.0.0.1:4000/sb/").unwrap();
        let plain = story_url(&base, &spec(BTreeMap::new(), false, Viewport::default())).unwrap();
        assert_eq!(
            plain.as_str(),
            "http://127.0.0.1:4000/sb/iframe.html?id=forms-button--primary&viewMode=story"
        );
        let globals = BTreeMap::from([
            ("locale".to_owned(), json!("fr-FR.UTF-8")),
            ("theme".to_owned(), json!("dark")),
        ]);
        let with_globals = story_url(&base, &spec(globals, false, Viewport::default())).unwrap();
        assert_eq!(
            with_globals.as_str(),
            "http://127.0.0.1:4000/sb/iframe.html"
        );
    }

    #[test]
    fn oversized_viewports_are_refused_up_front() {
        let viewport = |width, height, dpr_x100| Viewport {
            width,
            height,
            dpr_x100,
        };
        assert!(check_viewport(viewport(1200, 900, 200)).is_ok());
        assert!(check_viewport(viewport(16_384, 4096, 100)).is_ok());
        for bad in [
            viewport(0, 900, 100),
            viewport(1200, 900, 0),
            viewport(16_385, 10, 100),
            viewport(10_000, 10, 200),
            viewport(16_384, 4097, 100),
            viewport(9000, 9000, 100),
        ] {
            assert!(check_viewport(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn geometry_captures_full_page_and_caps_height() {
        let viewport = Viewport::default();
        let short = Geometry::new(
            &spec(BTreeMap::new(), false, viewport),
            &measure(1200.0, 400.0, 1.0),
        );
        assert_eq!((short.css_width, short.css_height), (1200, 900));
        assert!(!short.beyond_viewport && !short.truncated);

        let tall = Geometry::new(
            &spec(BTreeMap::new(), false, viewport),
            &measure(1200.0, 3000.0, 1.0),
        );
        assert_eq!(
            (tall.css_height, tall.beyond_viewport, tall.truncated),
            (3000, true, false)
        );

        let huge = Geometry::new(
            &spec(BTreeMap::new(), false, viewport),
            &measure(1200.0, 20_000.0, 2.0),
        );
        assert_eq!(
            (huge.css_height, huge.device_height(), huge.truncated),
            (8192, 16_384, true)
        );

        let square = Geometry::new(
            &spec(BTreeMap::new(), false, viewport),
            &measure(16_384.0, 16_384.0, 1.0),
        );
        assert_eq!(
            (square.css_width, square.css_height, square.truncated),
            (16_384, 4096, true)
        );
        let wide = Geometry::new(
            &spec(BTreeMap::new(), false, viewport),
            &measure(40_000.0, 16_384.0, 2.0),
        );
        assert_eq!((wide.device_width(), wide.device_height()), (16_384, 4096));
        assert!(wide.truncated);
        for g in [square, wide, huge] {
            let area = u64::from(g.device_width()) * u64::from(g.device_height());
            assert!(area <= MAX_PIXELS, "{g:?}");
        }

        let spoofed = Geometry::new(
            &spec(
                BTreeMap::new(),
                false,
                Viewport {
                    width: 1200,
                    height: 900,
                    dpr_x100: 200,
                },
            ),
            &measure(1200.0, 20_000.0, 0.1),
        );
        assert_eq!(
            (
                spoofed.css_height,
                spoofed.device_height(),
                spoofed.truncated
            ),
            (8192, 16_384, true)
        );
        let cropped = Geometry::new(
            &spec(BTreeMap::new(), true, viewport),
            &measure(1200.0, 20_000.0, 1.0),
        );
        assert_eq!(
            (
                cropped.css_height,
                cropped.beyond_viewport,
                cropped.truncated
            ),
            (900, false, false)
        );
    }

    #[test]
    fn device_rects_scale_clamp_and_dedupe() {
        let rects = [
            CssRect {
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 30.0,
            },
            CssRect {
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 30.0,
            },
            CssRect {
                x: -5.5,
                y: 95.0,
                width: 20.0,
                height: 20.0,
            },
            CssRect {
                x: 500.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
        ];
        assert_eq!(
            device_rects(&rects, 2.0, 200, 200),
            [
                Rect {
                    x: 20,
                    y: 40,
                    width: 100,
                    height: 60
                },
                Rect {
                    x: 0,
                    y: 190,
                    width: 29,
                    height: 10
                },
            ]
        );
    }
}
