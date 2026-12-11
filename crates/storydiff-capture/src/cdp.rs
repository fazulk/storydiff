use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// Screenshots of tall pages arrive as one multi-megabyte base64 frame.
const MAX_MESSAGE_BYTES: usize = 512 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CdpError {
    #[error("CDP connect failed: {0}")]
    Connect(String),
    #[error("CDP connection closed")]
    Closed,
    #[error("CDP {method} timed out")]
    Timeout { method: String },
    #[error("CDP {method} failed ({code}): {message}")]
    Protocol {
        method: String,
        code: i64,
        message: String,
    },
    #[error("malformed CDP response to {method}: {message}")]
    Malformed { method: String, message: String },
}

/// Something that went wrong inside a page independently of any command.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PageFault {
    #[error("page crashed")]
    Crashed,
    #[error("page target detached")]
    Detached,
    #[error("uncaught exception: {0}")]
    Exception(String),
}

impl PageFault {
    /// Crashes and detaches end the page for good; exceptions belong to one capture.
    pub fn is_fatal(&self) -> bool {
        !matches!(self, Self::Exception(_))
    }
}

/// Requests open longer than this (long polls, beacons) stop counting against network idle.
const STALE_REQUEST: Duration = Duration::from_secs(5);

type Reply = oneshot::Sender<Result<Value, CdpError>>;

struct Conn {
    outgoing: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, (String, Reply)>>,
    sessions: Mutex<HashMap<String, Arc<SessionShared>>>,
    closed: AtomicBool,
    timeout: Duration,
}

/// Browser-level CDP connection; cheap to clone, shared by every worker.
#[derive(Clone)]
pub struct Cdp {
    conn: Arc<Conn>,
}

impl std::fmt::Debug for Cdp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cdp")
            .field("closed", &self.conn.closed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Incoming {
    id: Option<u64>,
    result: Option<Value>,
    error: Option<RpcError>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

impl Cdp {
    /// Connects to a `ws://.../devtools/browser/<id>` endpoint; `timeout` is the default per-command deadline.
    pub async fn connect(ws_url: &str, timeout: Duration) -> Result<Self, CdpError> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _) = tokio_tungstenite::connect_async_with_config(ws_url, Some(config), true)
            .await
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        let (mut sink, mut stream) = socket.split();
        let (outgoing, mut queue) = mpsc::unbounded_channel::<String>();
        let conn = Arc::new(Conn {
            outgoing,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            timeout,
        });
        tokio::spawn(async move {
            while let Some(text) = queue.recv().await {
                if sink.send(Message::text(text)).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let reader = Arc::clone(&conn);
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                if let Message::Text(text) = message {
                    reader.dispatch(text.as_str());
                }
            }
            reader.shut_down();
        });
        Ok(Self { conn })
    }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.conn
            .call(None, method, params, self.conn.timeout)
            .await
    }

    /// Attaches to a target with `flatten: true` and starts routing its events.
    pub async fn attach(&self, target_id: &str) -> Result<CdpSession, CdpError> {
        let attached = self
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let id = attached["sessionId"]
            .as_str()
            .ok_or_else(|| CdpError::Malformed {
                method: "Target.attachToTarget".into(),
                message: "missing sessionId".into(),
            })?
            .to_owned();
        let shared = Arc::new(SessionShared::default());
        lock(&self.conn.sessions).insert(id.clone(), Arc::clone(&shared));
        Ok(CdpSession {
            cdp: self.clone(),
            id,
            shared,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.conn.closed.load(Ordering::Acquire)
    }
}

impl Conn {
    async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = Value::from(session);
        }
        let (reply, response) = oneshot::channel();
        {
            let mut pending = lock(&self.pending);
            if self.closed.load(Ordering::Acquire) {
                return Err(CdpError::Closed);
            }
            pending.insert(id, (method.to_owned(), reply));
        }
        let _pending = PendingGuard { conn: self, id };
        if self.outgoing.send(message.to_string()).is_err() {
            return Err(CdpError::Closed);
        }
        match tokio::time::timeout(timeout, response).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => Err(CdpError::Timeout {
                method: method.to_owned(),
            }),
        }
    }

    fn dispatch(&self, text: &str) {
        let Ok(mut incoming) = serde_json::from_str::<Incoming>(text) else {
            tracing::debug!(len = text.len(), "ignoring unparseable CDP message");
            return;
        };
        if let Some(id) = incoming.id {
            let Some((method, reply)) = lock(&self.pending).remove(&id) else {
                return;
            };
            let result = match incoming.error {
                Some(err) => Err(CdpError::Protocol {
                    method,
                    code: err.code,
                    message: err.message,
                }),
                None => Ok(incoming.result.take().unwrap_or(Value::Null)),
            };
            let _ = reply.send(result);
            return;
        }
        let Some(method) = incoming.method else {
            return;
        };
        if method == "Target.detachedFromTarget" {
            if let Some(gone) = incoming.params["sessionId"].as_str()
                && let Some(session) = lock(&self.sessions).remove(gone)
            {
                session.update(|state| state.record(PageFault::Detached));
            }
            return;
        }
        let Some(session_id) = incoming.session_id else {
            return;
        };
        let session = lock(&self.sessions).get(&session_id).cloned();
        if let Some(session) = session {
            session.update(|state| state.apply(&method, &incoming.params));
        }
    }

    fn shut_down(&self) {
        let replies: Vec<Reply> = {
            let mut pending = lock(&self.pending);
            self.closed.store(true, Ordering::Release);
            pending.drain().map(|(_, (_, reply))| reply).collect()
        };
        for reply in replies {
            let _ = reply.send(Err(CdpError::Closed));
        }
        for (_, session) in lock(&self.sessions).drain() {
            session.update(|state| state.record(PageFault::Detached));
        }
    }
}

struct PendingGuard<'a> {
    conn: &'a Conn,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        lock(&self.conn.pending).remove(&self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct SessionShared {
    state: Mutex<SessionState>,
    changed: Notify,
}

impl SessionShared {
    fn update(&self, f: impl FnOnce(&mut SessionState) -> bool) {
        if f(&mut lock(&self.state)) {
            self.changed.notify_waiters();
        }
    }

    async fn wait_for<T>(
        &self,
        deadline: Option<Instant>,
        mut check: impl FnMut(&SessionState, Instant) -> Wake<T>,
    ) -> Option<T> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let now = Instant::now();
            let retry_at = match check(&lock(&self.state), now) {
                Wake::Done(value) => return Some(value),
                Wake::OnChange => None,
                Wake::At(at) => Some(at),
            };
            let until = match (retry_at, deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if deadline.is_some_and(|d| now >= d) {
                return None;
            }
            match until {
                Some(until) => {
                    tokio::select! {
                        () = &mut notified => {}
                        () = tokio::time::sleep_until(until) => {}
                    }
                }
                None => notified.await,
            }
        }
    }
}

enum Wake<T> {
    Done(T),
    OnChange,
    At(Instant),
}

struct SessionState {
    inflight: HashMap<String, Instant>,
    last_network_activity: Instant,
    fault: Option<PageFault>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            inflight: HashMap::new(),
            last_network_activity: Instant::now(),
            fault: None,
        }
    }
}

impl SessionState {
    /// Folds one event into the state; returns whether anything a waiter reads changed.
    fn apply(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "Network.requestWillBeSent" => {
                let url = params["request"]["url"].as_str().unwrap_or_default();
                let kind = params["type"].as_str().unwrap_or_default();
                let Some(id) = params["requestId"].as_str() else {
                    return false;
                };
                if !blocks_network_idle(url, kind) {
                    return false;
                }
                let now = Instant::now();
                self.inflight.insert(id.to_owned(), now);
                self.last_network_activity = now;
                true
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                let finished = params["requestId"]
                    .as_str()
                    .is_some_and(|id| self.inflight.remove(id).is_some());
                if finished {
                    self.last_network_activity = Instant::now();
                }
                finished
            }
            "Runtime.exceptionThrown" => {
                let text =
                    exception_text(&params["exceptionDetails"]).unwrap_or("unknown exception");
                !is_benign_exception(text) && self.record(PageFault::Exception(text.to_owned()))
            }
            "Inspector.targetCrashed" => self.record(PageFault::Crashed),
            _ => false,
        }
    }

    /// Keeps the first fault, except that a fatal fault replaces an exception.
    fn record(&mut self, fault: PageFault) -> bool {
        let replace = match &self.fault {
            None => true,
            Some(current) => fault.is_fatal() && !current.is_fatal(),
        };
        if replace {
            self.fault = Some(fault);
        }
        replace
    }

    /// When the oldest still-relevant request goes stale, if any is in flight.
    fn active_requests_stale_at(&self, now: Instant) -> Option<Instant> {
        self.inflight
            .values()
            .map(|started| *started + STALE_REQUEST)
            .filter(|stale_at| *stale_at > now)
            .min()
    }
}

/// The message of a CDP `ExceptionDetails` object.
pub(crate) fn exception_text(details: &Value) -> Option<&str> {
    details["exception"]["description"]
        .as_str()
        .or_else(|| details["text"].as_str())
}

fn blocks_network_idle(url: &str, resource_type: &str) -> bool {
    const IGNORED_TYPES: [&str; 2] = ["WebSocket", "EventSource"];
    const IGNORED_URL_PARTS: [&str; 3] = ["/@vite/client", "/__webpack_hmr", "vite-hmr"];
    !IGNORED_TYPES.contains(&resource_type)
        && !url.starts_with("data:")
        && !url.starts_with("blob:")
        && !IGNORED_URL_PARTS.iter().any(|part| url.contains(part))
}

/// Chromium reports this layout warning as an uncaught error; it never affects rendering.
fn is_benign_exception(text: &str) -> bool {
    text.contains("ResizeObserver loop")
}

/// One attached target on the shared browser connection.
pub struct CdpSession {
    cdp: Cdp,
    id: String,
    shared: Arc<SessionShared>,
}

impl std::fmt::Debug for CdpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpSession").field("id", &self.id).finish()
    }
}

impl CdpSession {
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.send_with_timeout(method, params, self.cdp.conn.timeout)
            .await
    }

    pub async fn send_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        self.cdp
            .conn
            .call(Some(&self.id), method, params, timeout)
            .await
    }

    /// Whether no fresh request was in flight for `idle` before `timeout` ran out.
    pub async fn wait_network_idle(&self, idle: Duration, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        self.shared
            .wait_for(Some(deadline), |state, now| {
                if let Some(stale_at) = state.active_requests_stale_at(now) {
                    return Wake::At(stale_at);
                }
                let quiet_at = state.last_network_activity + idle;
                if quiet_at <= now {
                    Wake::Done(())
                } else {
                    Wake::At(quiet_at)
                }
            })
            .await
            .is_some()
    }

    pub fn inflight_requests(&self) -> usize {
        lock(&self.shared.state).inflight.len()
    }

    /// Forgets uncaught exceptions so far; crashes and detaches stay recorded.
    pub fn clear_exceptions(&self) {
        let mut state = lock(&self.shared.state);
        if state.fault.as_ref().is_some_and(|f| !f.is_fatal()) {
            state.fault = None;
        }
    }

    pub fn fault(&self) -> Option<PageFault> {
        lock(&self.shared.state).fault.clone()
    }

    /// Resolves with the fault recorded since the last `clear_exceptions`.
    pub async fn next_fault(&self) -> PageFault {
        self.shared
            .wait_for(None, |state, _| match &state.fault {
                Some(fault) => Wake::Done(fault.clone()),
                None => Wake::OnChange,
            })
            .await
            .unwrap_or(PageFault::Detached)
    }
}

impl Drop for CdpSession {
    fn drop(&mut self) {
        lock(&self.cdp.conn.sessions).remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_filter_ignores_streams_inline_data_and_hmr() {
        assert!(blocks_network_idle("http://127.0.0.1:1/main.js", "Script"));
        assert!(blocks_network_idle("http://x/api", "Fetch"));
        for (url, kind) in [
            ("ws://localhost:6006/storybook-server-channel", "WebSocket"),
            ("http://localhost:6006/events", "EventSource"),
            ("data:image/png;base64,AAAA", "Image"),
            ("blob:http://x/123", "Image"),
            ("http://localhost:6006/@vite/client", "Script"),
            ("http://localhost:6006/__webpack_hmr", "Other"),
            ("http://localhost:6006/?token=vite-hmr", "Other"),
        ] {
            assert!(!blocks_network_idle(url, kind), "{url}");
        }
    }

    fn sent(id: &str, url: &str) -> Value {
        json!({ "requestId": id, "type": "Fetch", "request": { "url": url } })
    }

    #[test]
    fn state_tracks_requests() {
        let mut state = SessionState::default();
        assert!(state.apply("Network.requestWillBeSent", &sent("1", "http://x/a")));
        assert!(!state.apply(
            "Network.requestWillBeSent",
            &sent("2", "data:text/plain,hi")
        ));
        assert!(state.apply("Network.requestWillBeSent", &sent("3", "http://x/b")));
        assert!(!state.apply("Network.dataReceived", &json!({ "requestId": "1" })));
        assert_eq!(state.inflight.len(), 2);
        assert!(state.apply("Network.loadingFinished", &json!({ "requestId": "1" })));
        assert!(state.apply("Network.loadingFailed", &json!({ "requestId": "3" })));
        assert!(!state.apply("Network.loadingFinished", &json!({ "requestId": "3" })));
        assert!(state.inflight.is_empty());
    }

    #[test]
    fn stale_requests_stop_blocking_idle() {
        let mut state = SessionState::default();
        state.apply("Network.requestWillBeSent", &sent("poll", "http://x/poll"));
        let started = state.inflight["poll"];
        assert_eq!(
            state.active_requests_stale_at(started),
            Some(started + STALE_REQUEST)
        );
        assert_eq!(
            state.active_requests_stale_at(started + STALE_REQUEST),
            None
        );
    }

    #[test]
    fn crashes_outrank_and_outlive_exceptions() {
        let mut state = SessionState::default();
        let exception = |text: &str| json!({ "exceptionDetails": { "text": "Uncaught", "exception": { "description": text } } });
        assert!(state.apply("Runtime.exceptionThrown", &exception("Error: boom")));
        assert!(!state.apply("Runtime.exceptionThrown", &exception("Error: second")));
        assert!(!state.apply(
            "Runtime.exceptionThrown",
            &json!({ "exceptionDetails": { "text": "ResizeObserver loop completed with undelivered notifications." } }),
        ));
        assert_eq!(
            state.fault,
            Some(PageFault::Exception("Error: boom".into()))
        );
        assert!(state.apply("Inspector.targetCrashed", &json!({})));
        assert!(!state.record(PageFault::Exception("late".into())));
        assert_eq!(state.fault, Some(PageFault::Crashed));
    }
}
