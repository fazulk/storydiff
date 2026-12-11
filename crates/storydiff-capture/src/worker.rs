use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::future::try_join_all;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use storydiff_core::{
    CaptureError, CapturePhase, MediaType, NavKind, Rect, RunDefaults, SnapshotSpec, StoryEntry,
    StoryId,
};
use url::Url;

use crate::AGENT_JS;
use crate::browser::Browser;
use crate::cdp::{Cdp, CdpError, CdpSession, PageFault, exception_text};
use crate::params::{StoryMeta, StoryPlan, resolve_plan};

/// Chromium cannot encode screenshots taller or wider than this many device pixels.
const MAX_CAPTURE_PX: u32 = 16_384;
const BOOT_TIMEOUT: Duration = Duration::from_secs(30);
const META_TIMEOUT: Duration = Duration::from_secs(30);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(60);
/// The agent reports its own timeout with a precise phase; this grace lets that reply arrive
/// before the Rust-side deadline cuts the call off.
const AGENT_REPLY_GRACE: Duration = Duration::from_secs(2);
const NETWORK_IDLE_CAP: Duration = Duration::from_secs(5);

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
            tab: None,
            stories_on_tab: 0,
            last_story: None,
        }
    }

    /// Reads the story's merged parameters in the hot tab and resolves its snapshot specs.
    pub async fn plan_story(
        &mut self,
        story: &StoryEntry,
        defaults: &RunDefaults,
    ) -> Result<StoryPlan, CaptureError> {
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
                Err(failure.at(NavKind::Hot))
            }
        }
    }

    /// Captures in the reused tab by switching stories over Storybook's channel.
    pub async fn shoot_hot(&mut self, spec: &SnapshotSpec) -> Result<Shot, CaptureError> {
        let started = Instant::now();
        let new_story = self.last_story.as_ref() != Some(&spec.story.id);
        if new_story && self.stories_on_tab >= self.recycle_every {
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
                Err(failure.at(NavKind::Hot))
            }
        }
    }

    /// Captures in a brand-new browser context that loads the story URL directly.
    pub async fn shoot_cold(
        browser: &Browser,
        base_url: &Url,
        spec: &SnapshotSpec,
        is_chromatic_ua: bool,
    ) -> Result<Shot, CaptureError> {
        let started = Instant::now();
        let fail = |f: Failure| f.at(NavKind::Cold);
        let url =
            story_url(base_url, spec).map_err(|e| fail(Failure::new(CapturePhase::Navigate, e)))?;
        let user_agent = browser.user_agent_override(is_chromatic_ua);
        let tab = Tab::open(browser.cdp(), &url, user_agent.as_deref(), Some(spec))
            .await
            .map_err(fail)?;
        capture(&tab.session, spec)
            .await
            .map(|frame| frame.into_shot(NavKind::Cold, started))
            .map_err(fail)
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
        if let Err(err) = cdp
            .send(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": context_id }),
            )
            .await
            && !cdp.is_closed()
        {
            tracing::warn!(%err, context_id, "failed to dispose browser context");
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

async fn emulate(session: &CdpSession, spec: &SnapshotSpec) -> Result<(), Failure> {
    let nav = cdp_failure(CapturePhase::Navigate);
    let viewport = spec.mode.viewport;
    let media = spec.mode.media;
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
        screenshot(session, spec, &measure).await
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
        ignore_rects: device_rects(
            &measure.ignore_rects,
            geometry.dpr,
            geometry.device_width(),
            geometry.device_height(),
        ),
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
        return Err(Failure {
            phase: reply.phase.as_deref().map_or(phase, agent_phase),
            message: reply.message.unwrap_or_else(|| "agent call failed".into()),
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

fn story_url(base: &Url, spec: &SnapshotSpec) -> Result<Url, url::ParseError> {
    let mut url = base.join("iframe.html")?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("id", spec.story.id.as_str())
            .append_pair("viewMode", "story");
        if !spec.mode.globals.is_empty() {
            query.append_pair("globals", &encode_globals(&spec.mode.globals));
        }
    }
    Ok(url)
}

/// Storybook's URL globals syntax: `key:value;nested.key:value;flag:!true`.
fn encode_globals(globals: &BTreeMap<String, Value>) -> String {
    fn push(out: &mut Vec<String>, key: &str, value: &Value) {
        match value {
            Value::String(s) => out.push(format!("{key}:{s}")),
            Value::Bool(b) => out.push(format!("{key}:!{b}")),
            Value::Null => out.push(format!("{key}:!null")),
            Value::Number(n) => out.push(format!("{key}:{n}")),
            Value::Object(map) => {
                for (k, v) in map {
                    push(out, &format!("{key}.{k}"), v);
                }
            }
            Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    push(out, &format!("{key}[{i}]"), v);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (key, value) in globals {
        push(&mut out, key, value);
    }
    out.join(";")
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
        let dpr = if measure.dpr > 0.0 {
            measure.dpr
        } else {
            viewport.dpr_f64()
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
        let max_css = (f64::from(MAX_CAPTURE_PX) / dpr).floor() as u32;
        let full_width = viewport.width.max(measure.scroll_width.ceil() as u32);
        let full_height = viewport.height.max(measure.scroll_height.ceil() as u32);
        let css_width = full_width.min(max_css);
        let css_height = full_height.min(max_css);
        Self {
            css_width,
            css_height,
            dpr,
            beyond_viewport: css_width != viewport.width || css_height != viewport.height,
            truncated: full_width > max_css || full_height > max_css,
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
struct Failure {
    phase: CapturePhase,
    message: String,
}

impl Failure {
    fn new(phase: CapturePhase, message: impl ToString) -> Self {
        Self {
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

    fn at(self, nav: NavKind) -> CaptureError {
        CaptureError {
            phase: self.phase,
            nav,
            message: self.message,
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
    use storydiff_core::{CaptureOptions, DiffOptions, Mode, Viewport};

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
    fn story_url_carries_id_and_encoded_globals() {
        let base = Url::parse("http://127.0.0.1:4000/sb/").unwrap();
        let plain = story_url(&base, &spec(BTreeMap::new(), false, Viewport::default())).unwrap();
        assert_eq!(
            plain.as_str(),
            "http://127.0.0.1:4000/sb/iframe.html?id=forms-button--primary&viewMode=story"
        );
        let globals = BTreeMap::from([
            ("theme".to_owned(), json!("dark")),
            ("rtl".to_owned(), json!(true)),
        ]);
        let url = story_url(&base, &spec(globals, false, Viewport::default())).unwrap();
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs[2], ("globals".into(), "rtl:!true;theme:dark".into()));
    }

    #[test]
    fn globals_encode_nested_values() {
        let globals = BTreeMap::from([
            (
                "backgrounds".to_owned(),
                json!({ "value": "dark", "grid": false }),
            ),
            ("zoom".to_owned(), json!(2)),
            ("tags".to_owned(), json!(["a", null])),
        ]);
        assert_eq!(
            encode_globals(&globals),
            "backgrounds.grid:!false;backgrounds.value:dark;tags[0]:a;tags[1]:!null;zoom:2"
        );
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
