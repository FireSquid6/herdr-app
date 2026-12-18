//! Per-tab CEF UI-thread automation. The caller owns deadlines and grants,
//! including the separate sensitive grant for `response` and explicit `eval`.
pub(super) mod history;
mod semantic;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cef::{rc::Rc as _, *};
use gpui::http_client::Url;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_unrelated_and_late_replies_and_invalidates_refs_on_navigation() {
        let mut state = Mailbox {
            waiting: Some(42),
            has_snapshot: true,
            ..Mailbox::default()
        };
        state.record(1, true, b"{}");
        assert!(state.reply.is_none());
        state.record(42, true, b"{\"ok\":true}");
        state.record(42, false, b"{}");
        assert_eq!(state.reply.take().unwrap().unwrap(), b"{\"ok\":true}");
        state.event("Page.frameNavigated", br#"{"frame":{"parentId":"main"}}"#);
        assert!(state.has_snapshot);
        state.event("Page.navigatedWithinDocument", br#"{"frameId":"main"}"#);
        assert!(!state.has_snapshot);
        assert_eq!(state.generation, 1);
    }

    #[test]
    fn screenshot_and_eval_plans_are_explicit() {
        assert!(plan(&json!({"op":"Runtime.evaluate","expression":"1"})).is_err());
        assert_eq!(
            plan(&json!({"op":"eval","expression":"1"})).unwrap()[0]["method"],
            "Runtime.evaluate"
        );
        let full = plan(&json!({"op":"screenshot","full_page":true})).unwrap();
        assert_eq!(full[0]["method"], "Page.getLayoutMetrics");
        assert_eq!(full[1]["params"]["clip"]["$prev"], "/cssContentSize");
        let element = plan(&json!({"op":"screenshot","ref":"elem"})).unwrap();
        assert_eq!(element[3]["method"], "Page.captureScreenshot");
        assert_eq!(element[3]["params"]["clip"]["$prev"], "");
    }

    #[test]
    fn eval_returns_an_envelope_even_for_strings_and_error_objects() {
        for value in [json!("test"), json!({"error":"data"}), Value::Null] {
            let raw = json!({"result":{"value":value}});
            assert_eq!(
                unwrap_result("Runtime.evaluate", raw, true).unwrap(),
                json!({"value":value})
            );
        }
        assert!(unwrap_result("Runtime.evaluate", json!({"exceptionDetails":{}}), true).is_err());
    }

    #[test]
    fn upload_uses_the_remote_object_id() {
        let result = unwrap_result(
            "Runtime.callFunctionOn",
            json!({"result":{"objectId":"handle"}}),
            false,
        )
        .unwrap();
        let mut steps =
            plan(&json!({"op":"upload","ref":"element","path":std::env::current_dir().unwrap()}))
                .unwrap();
        let params = &mut steps[3]["params"];
        substitute(params, &result).unwrap();
        assert_eq!(params["objectId"], "handle");
    }

    #[test]
    fn chained_steps_use_typed_evaluated_values() {
        let result = unwrap_result(
            "Runtime.evaluate",
            json!({"result":{"value":{"a/b":[2.5]}}}),
            false,
        )
        .unwrap();
        let mut params = json!({"points":[{"x":{"$prev":"/a~1b/0"}}]});
        substitute(&mut params, &result).unwrap();
        assert_eq!(params, json!({"points":[{"x":2.5}]}));
        assert!(substitute(&mut json!({"$prev":"/missing"}), &result).is_err());
        assert!(unwrap_result("Runtime.evaluate", json!({"exceptionDetails":{}}), false).is_err());
        assert!(
            unwrap_result(
                "Runtime.evaluate",
                json!({"result":{"value":{"error":"stale ref"}}}),
                false
            )
            .is_err()
        );
    }
}

fn check_origin(host: &BrowserHost, origin: &str) -> Result<()> {
    let frame = host
        .browser()
        .and_then(|browser| browser.main_frame())
        .context("no main frame")?;
    let current = CefString::from(&frame.url()).to_string();
    ensure!(
        super::web_origin(&current)? == origin,
        "automation origin changed"
    );
    Ok(())
}

fn substitute(params: &mut Value, previous: &Value) -> Result<()> {
    match params {
        Value::Object(fields) if fields.len() == 1 && fields.contains_key("$prev") => {
            let pointer = fields["$prev"].as_str().context("invalid step pointer")?;
            *params = previous
                .pointer(pointer)
                .context("missing step result")?
                .clone();
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                substitute(field, previous)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                substitute(item, previous)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn unwrap_result(method: &str, mut result: Value, explicit_eval: bool) -> Result<Value> {
    ensure!(
        result.get("exceptionDetails").is_none(),
        "browser evaluation failed"
    );
    if method == "Runtime.evaluate" {
        result = result["result"]["value"].take();
        if explicit_eval {
            return Ok(json!({"value":result}));
        }
    }
    if let Some(error) = result["error"].as_str() {
        bail!("{}", error.chars().take(256).collect::<String>());
    }
    Ok(result)
}

// Clipboard fences count up from one. Agent and local AT commands share a separate high range.
static NEXT_ID: AtomicI32 = AtomicI32::new(1 << 30);
pub(super) fn next_id() -> Result<i32> {
    NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| anyhow::anyhow!("automation ids exhausted"))
}
pub(super) fn send(host: &BrowserHost, method: &str, params: &Value) -> Result<()> {
    submit(host, next_id()?, method, params)
}
pub(super) fn submit(host: &BrowserHost, id: i32, method: &str, params: &Value) -> Result<()> {
    let packet = serde_json::to_vec(&json!({"id":id,"method":method,"params":params}))?;
    ensure!(
        host.send_dev_tools_message(Some(&packet)) == 1,
        "could not submit browser command"
    );
    Ok(())
}

thread_local! {
    static DIAGNOSTIC_USERS: RefCell<HashMap<i32, usize>> = RefCell::default();
}

// CEF shares these in-process protocol domains between observers of a host.
pub(super) struct Diagnostics {
    host: BrowserHost,
    browser: i32,
}

impl Diagnostics {
    pub(super) fn enable(host: &BrowserHost) -> Result<Self> {
        let browser = host.browser().context("missing browser for diagnostics")?.identifier();
        let first = DIAGNOSTIC_USERS.with_borrow_mut(|users| {
            let count = users.entry(browser).or_default();
            *count += 1;
            *count == 1
        });
        let lease = Self { host: host.clone(), browser };
        if first {
            send(host, "Runtime.enable", &json!({}))?;
            send(host, "Network.enable", &json!({"maxTotalBufferSize":8388608,"maxResourceBufferSize":1048576,"maxPostDataSize":0}))?;
        }
        Ok(lease)
    }
}

impl Drop for Diagnostics {
    fn drop(&mut self) {
        let last = DIAGNOSTIC_USERS.with_borrow_mut(|users| {
            let count = users.get_mut(&self.browser).expect("active diagnostics lease");
            *count -= 1;
            if *count != 0 { return false; }
            users.remove(&self.browser);
            true
        });
        if last {
            let _ = send(&self.host, "Network.disable", &json!({}));
            let _ = send(&self.host, "Runtime.disable", &json!({}));
        }
    }
}

#[derive(Default)]
struct Mailbox {
    generation: u64,
    history: history::History,
    has_snapshot: bool,
    rule: Option<Rule>,
    waiting: Option<i32>,
    reply: Option<Result<Vec<u8>>>,
}

type Shared = Arc<Mutex<Mailbox>>;

impl Mailbox {
    fn record(&mut self, id: i32, success: bool, bytes: &[u8]) {
        if self.waiting != Some(id) {
            return;
        }
        self.waiting = None;
        self.reply = Some(if !success {
            Err(anyhow::anyhow!("browser command failed"))
        } else if bytes.len() > 16 * 1024 * 1024 {
            Err(anyhow::anyhow!("browser result too large"))
        } else {
            Ok(bytes.to_vec())
        });
    }

    fn event(&mut self, method: &str, bytes: &[u8]) {
        let navigation = matches!(
            method,
            "Page.frameNavigated" | "Page.navigatedWithinDocument"
        );
        if !navigation
            && (bytes.len() > 512 * 1024
                || !matches!(
                    method,
                    "Runtime.consoleAPICalled"
                        | "Runtime.exceptionThrown"
                        | "Network.requestWillBeSent"
                        | "Network.responseReceived"
                        | "Network.loadingFailed"
                ))
        {
            return;
        }
        let Ok(event) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if navigation && event["frame"]["parentId"].is_null() {
            self.generation += 1;
            self.has_snapshot = false;
        }
        self.history.event(method, event);
    }
}

wrap_dev_tools_message_observer! {
    struct Observer { shared: Shared }
    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, id: i32,
            success: i32, result: Option<&[u8]>) {
            if let Ok(mut state) = self.shared.lock() {
                state.record(id, success == 1, result.unwrap_or(b"{}"));
            }
        }
        fn on_dev_tools_event(&self, browser: Option<&mut Browser>, method: Option<&CefString>,
            params: Option<&[u8]>) {
            let (Some(method), Some(bytes)) = (method, params) else {return};
            let method = method.to_string();
            if method == "Fetch.requestPaused" {
                if let Some(host) = browser.and_then(|browser| browser.host()) {
                    resume(host, bytes, self.shared.clone());
                }
            } else if let Ok(mut state) = self.shared.lock() {
                state.event(&method, bytes);
            }
        }
        fn on_dev_tools_agent_detached(&self, _browser: Option<&mut Browser>) {
            if let Ok(mut state) = self.shared.lock() {
                *state = Mailbox {generation: state.generation + 1, ..Mailbox::default()};
            }
        }
    }
}

struct Rule {
    url: String,
    origin: String,
    status: u64,
    body: String,
}
impl Rule {
    fn parse(request: &Value, origin: &str) -> Result<Self> {
        let raw = request["url"].as_str().context("invalid mock URL")?;
        ensure!(
            super::web_origin(raw)? == origin && !raw.contains('#'),
            "mock requires an exact same-origin URL"
        );
        let url = Url::parse(raw)?;
        ensure!(
            [
                "headers",
                "credentials",
                "username",
                "password",
                "responseHeaders"
            ]
            .iter()
            .all(|key| request.get(*key).is_none()),
            "mock headers and credentials are not supported"
        );
        let status = request
            .get("status")
            .unwrap_or(&json!(200))
            .as_u64()
            .context("invalid mock status")?;
        ensure!((200..=599).contains(&status), "invalid mock status");
        let body = match request.get("body") {
            Some(value) => value.as_str().context("invalid mock body")?,
            None => "",
        };
        ensure!(body.len() <= 256 * 1024, "mock body too large");
        Ok(Self {
            url: url.into(),
            origin: origin.into(),
            status,
            body: STANDARD.encode(body),
        })
    }
    fn pattern(&self) -> String {
        self.url
            .replace('\\', "\\\\")
            .replace('*', "\\*")
            .replace('?', "\\?")
    }
    fn fulfill(&self, id: &str) -> Value {
        json!({"requestId":id,"responseCode":self.status,"body":self.body,"responseHeaders":[
            {"name":"Content-Type","value":"text/plain; charset=utf-8"},
            {"name":"X-Content-Type-Options","value":"nosniff"},
            {"name":"Content-Security-Policy","value":"default-src 'none'; sandbox"},
            {"name":"Cache-Control","value":"no-store"}]})
    }
}

// Fetch can pause a request when there is no command being polled. Resume on
// the next UI turn, never re-enter CDP from an observer callback.
wrap_task! {
    struct Resume { host: BrowserHost, shared: Shared, id: String, url: String }
    impl Task {
        fn execute(&self) {
            let reply = self.shared.lock().ok().and_then(|state| {
                let rule = state.rule.as_ref()?;
                (rule.url == self.url).then(|| (rule.origin.clone(), rule.fulfill(&self.id)))
            });
            if let Some((origin, params)) = reply
                && check_origin(&self.host, &origin).is_ok()
                && send(&self.host, "Fetch.fulfillRequest", &params).is_ok() {
                return;
            }
            let _ = send(&self.host, "Fetch.continueRequest", &json!({"requestId":self.id}));
        }
    }
}
fn resume(host: BrowserHost, bytes: &[u8], shared: Shared) {
    if bytes.len() <= 1024 * 1024
        && let Ok(event) = serde_json::from_slice::<Value>(bytes)
        && let Some(id) = event["requestId"].as_str()
    {
        let url = event["request"]["url"].as_str().unwrap_or_default();
        let mut task = Resume::new(host.clone(), shared, id.into(), url.into());
        if post_task(ThreadId::UI, Some(&mut task)) == 1 {
            return;
        }
    }
    let _ = send(&host, "Fetch.disable", &json!({}));
}

#[cfg(test)]
#[test]
fn mocks_are_exact_same_origin_and_cannot_inject_headers() {
    let origin = "https://example.org";
    for bad in [
        "https://evil.org/",
        "https://user@example.org/",
        "file:///etc/hosts",
    ] {
        assert!(Rule::parse(&json!({"url":bad}), origin).is_err());
    }
    assert!(Rule::parse(&json!({"url":origin,"headers":{"Set-Cookie":"x"}}), origin).is_err());
    let rule = Rule::parse(
        &json!({"url":"https://example.org/*?a","body":"hi"}),
        origin,
    )
    .unwrap();
    assert_eq!(rule.pattern(), r"https://example.org/\*\?a");
    assert_eq!(rule.fulfill("r")["body"], "aGk=");
}

fn step(method: &str, params: Value) -> Value {
    json!({"method":method,"params":params})
}

fn steps_of(plan: Value) -> Result<Vec<Value>> {
    let Value::Array(steps) = plan else {
        bail!("invalid automation plan")
    };
    Ok(steps)
}

fn screenshot(request: &Value) -> Result<Value> {
    let mut steps = Vec::new();
    if request["annotate"] == true {
        steps.extend(steps_of(semantic::plan(
            &json!({"op":"snapshot","annotate":true}),
        )?)?);
    }
    let mut params = json!({"format":"png","fromSurface":true,"captureBeyondViewport":false});
    if !request["ref"].is_null() || request["full_page"] == true {
        params["captureBeyondViewport"] = json!(true);
        if !request["ref"].is_null() {
            ensure!(request["full_page"] != true, "select element or full page");
            steps.extend(steps_of(semantic::plan(
                &json!({"op":"bounds","ref":request["ref"]}),
            )?)?);
            params["clip"] = json!({"$prev":""});
        } else {
            steps.push(step("Page.getLayoutMetrics", json!({})));
            params["clip"] = json!({"$prev":"/cssContentSize"});
        }
    }
    steps.push(step("Page.captureScreenshot", params));
    Ok(Value::Array(steps))
}

fn plan(request: &Value) -> Result<Value> {
    let command = match request["op"].as_str() {
        Some("screenshot") => return screenshot(request),
        Some("viewport") => {
            for key in ["width", "height"] {
                ensure!(
                    request[key]
                        .as_u64()
                        .is_some_and(|size| (1..=4096).contains(&size)),
                    "invalid viewport size"
                );
            }
            step(
                "Emulation.setDeviceMetricsOverride",
                json!({"width":request["width"],"height":request["height"],
                    "deviceScaleFactor":1,"mobile":false}),
            )
        }
        Some("theme") => {
            let features = match request["theme"].as_str() {
                Some("dark" | "light") => {
                    json!([{"name":"prefers-color-scheme","value":request["theme"]}])
                }
                Some("system" | "auto") => json!([]),
                _ => bail!("invalid theme"),
            };
            step("Emulation.setEmulatedMedia", json!({"features":features}))
        }
        Some("eval") => {
            let expression = request["expression"]
                .as_str()
                .context("missing expression")?;
            ensure!(expression.len() <= 256 * 1024, "expression too large");
            step(
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true,"awaitPromise":true,"timeout":5000}),
            )
        }
        Some("response") => step(
            "Network.getResponseBody",
            json!({"requestId":request["id"]}),
        ),
        Some("unmock") => step("Fetch.disable", json!({})),
        _ => return semantic::plan(request),
    };
    Ok(Value::Array(vec![command]))
}

// The native AX tree supplies computed names and relationships missing from
// DOM heuristics. Never return AX values, raw attributes or backend node IDs.
fn accessibility(tree: &Value) -> Value {
    let Some(nodes) = tree["nodes"].as_array() else {
        return json!([]);
    };
    let mut rows = Vec::new();
    for node in nodes {
        let role = node["role"]["value"].as_str().unwrap_or_default();
        if node["ignored"] == true
            || matches!(
                role,
                "" | "none" | "generic" | "StaticText" | "InlineTextBox"
            )
        {
            continue;
        }
        let name: String = node["name"]["value"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(160)
            .collect();
        rows.push(json!({"role":role,"name":name,"id":node["nodeId"],"parent":node["parentId"]}));
        if rows.len() == 256 {
            break;
        }
    }
    Value::Array(rows)
}

#[test]
fn accessibility_excludes_control_values_and_static_text() {
    let tree = json!({"nodes":[{"role":{"value":"textbox"},"name":{"value":"field"},"value":{"value":"private"}}, {"role":{"value":"StaticText"},"name":{"value":"private"}}]});
    let rows = accessibility(&tree);
    assert_eq!(rows[0]["name"], "field");
    assert!(!rows.to_string().contains("private"));
}

struct Pending {
    accessibility: Value,
    origin: String,
    generation: u64,
    steps: VecDeque<Value>,
    diagnostics: Option<Value>,
    op: String,
}

pub struct Engine {
    host: BrowserHost,
    pressed: Option<(&'static str, Value)>,
    _diagnostics: Diagnostics,
    _registration: Registration,
    shared: Shared,
    pending: Option<Pending>,
    viewport: bool,
    media: bool,
    fetch: bool,
}

impl Engine {
    pub fn new(host: BrowserHost) -> Result<Self> {
        let shared = Shared::default();
        let mut observer = Observer::new(shared.clone());
        let registration = host
            .add_dev_tools_message_observer(Some(&mut observer))
            .context("could not observe browser")?;
        send(&host, "Page.enable", &json!({}))?;
        let diagnostics = match Diagnostics::enable(&host) {
            Ok(diagnostics) => diagnostics,
            Err(error) => {
                let _ = send(&host, "Page.disable", &json!({}));
                return Err(error);
            }
        };
        Ok(Self {
            host,
            pressed: None,
            _diagnostics: diagnostics,
            _registration: registration,
            shared,
            pending: None,
            viewport: false,
            media: false,
            fetch: false,
        })
    }

    pub fn start(&mut self, request: Value) -> Result<()> {
        ensure!(self.pending.is_none(), "automation busy");
        let origin = request["origin"].as_str().context("missing origin")?;
        check_origin(&self.host, origin)?;
        let mut state = self.shared.lock().unwrap();
        ensure!(
            state.has_snapshot || (request["ref"].is_null() && request["to"].is_null()),
            "stale element reference; take a new snapshot"
        );
        let mut pending = Pending {
            accessibility: Value::Null,
            origin: origin.into(),
            generation: state.generation,
            steps: VecDeque::new(),
            diagnostics: None,
            op: request["op"].as_str().context("missing operation")?.into(),
        };
        match request["op"].as_str() {
            Some("console" | "network") => pending.diagnostics = Some(request.clone()),
            Some("mock") => {
                let rule = Rule::parse(&request, origin)?;
                pending.steps.push_back(step(
                    "Fetch.enable",
                    json!({"patterns":[{"urlPattern":rule.pattern(),"requestStage":"Request"}]}),
                ));
                state.rule = Some(rule);
                self.fetch = true;
            }
            op => {
                if op == Some("response") {
                    let id = request["id"].as_str().context("missing response id")?;
                    ensure!(
                        state.history.can_read(id, origin),
                        "response unavailable for this origin"
                    );
                }
                pending.steps = steps_of(plan(&request)?)?.into();
                if op == Some("snapshot") {
                    pending
                        .steps
                        .push_front(step("Accessibility.getFullAXTree", json!({"depth":20})));
                }
                ensure!(!pending.steps.is_empty(), "empty automation plan");
                if op == Some("unmock") {
                    state.rule = None;
                }
                self.viewport |= op == Some("viewport");
                self.media |= op == Some("theme");
            }
        }
        drop(state);
        self.pending = Some(pending);
        if let Err(error) = self.dispatch(&Value::Null) {
            self.cancel();
            return Err(error);
        }
        Ok(())
    }

    fn dispatch(&mut self, previous: &Value) -> Result<()> {
        let pending = self.pending.as_ref().context("no pending request")?;
        let Some(step) = pending.steps.front() else {
            return Ok(());
        };
        let method = step["method"].as_str().context("invalid automation step")?;
        let mut params = step["params"].clone();
        substitute(&mut params, previous)?;
        if method == "Page.captureScreenshot"
            && let Some(clip) = params.get_mut("clip")
        {
            let width = clip["width"].as_f64().context("missing clip width")?;
            let height = clip["height"].as_f64().context("missing clip height")?;
            ensure!(
                width > 0.
                    && height > 0.
                    && width <= 16384.
                    && height <= 16384.
                    && width * height <= 32_000_000.,
                "invalid or oversized screenshot"
            );
            clip["scale"] = json!(1);
        }
        check_origin(&self.host, &pending.origin)?;
        let id = next_id()?;
        let mut state = self.shared.lock().unwrap();
        ensure!(state.generation == pending.generation, "page navigated");
        state.waiting = Some(id);
        drop(state);
        submit(&self.host, id, method, &params)?;
        // Cancellation between protocol steps must not leave an input held.
        match params["type"].as_str() {
            Some("mousePressed") => {
                self.pressed = Some((
                    "Input.dispatchMouseEvent",
                    json!({"type":"mouseReleased","button":"left","x":-1,"y":-1,"buttons":0}),
                ))
            }
            Some("keyDown") => {
                self.pressed = Some((
                    "Input.dispatchKeyEvent",
                    json!({"type":"keyUp","key":params["key"],"windowsVirtualKeyCode":params["windowsVirtualKeyCode"]}),
                ))
            }
            Some("mouseReleased" | "keyUp") => self.pressed = None,
            _ => (),
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Result<Value>> {
        self.pending.as_ref()?;
        match self.advance() {
            Ok(None) => None,
            Ok(Some(result)) => {
                self.pending = None;
                Some(Ok(result))
            }
            Err(error) => {
                self.cancel();
                Some(Err(error))
            }
        }
    }

    fn advance(&mut self) -> Result<Option<Value>> {
        let pending = self.pending.as_mut().context("no pending request")?;
        check_origin(&self.host, &pending.origin)?;
        let mut state = self.shared.lock().unwrap();
        ensure!(state.generation == pending.generation, "page navigated");
        if let Some(request) = pending.diagnostics.take() {
            return Ok(Some(if request["op"] == "console" {
                state.history.console(request["level"].as_str())
            } else {
                state.history.network(request["failed"] == true)
            }));
        }
        let Some(reply) = state.reply.take() else {
            return Ok(None);
        };
        drop(state);
        let step = pending.steps.front().context("unexpected reply")?;
        let method = step["method"].as_str().context("invalid automation step")?;
        let mut result = unwrap_result(
            method,
            serde_json::from_slice(&reply?)?,
            pending.op == "eval",
        )?;
        if method == "Accessibility.getFullAXTree" {
            pending.accessibility = accessibility(&result);
        }
        if method == "Fetch.disable" {
            self.fetch = false;
        }
        pending.steps.pop_front();
        if pending.steps.is_empty() {
            if pending.op == "snapshot" {
                self.shared.lock().unwrap().has_snapshot = true;
                if let Some(fields) = result.as_object_mut() {
                    fields.insert("accessibility".into(), pending.accessibility.take());
                }
            }
            return Ok(Some(result));
        }
        self.dispatch(&result)?;
        Ok(None)
    }

    pub fn cancel(&mut self) {
        if let Some((method, params)) = self.pressed.take() {
            let _ = send(&self.host, method, &params);
        }
        let disable = self
            .pending
            .take()
            .and_then(|mut pending| pending.steps.pop_front())
            .is_some_and(|step| step["method"] == "Fetch.enable");
        let mut state = self.shared.lock().unwrap();
        state.waiting = None;
        state.reply = None;
        if disable {
            state.rule = None;
        }
        drop(state);
        if disable {
            let _ = send(&self.host, "Fetch.disable", &json!({}));
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.lock().unwrap().rule = None;
        if self.fetch {
            let _ = send(&self.host, "Fetch.disable", &json!({}));
        }
        if self.viewport {
            let _ = send(
                &self.host,
                "Emulation.clearDeviceMetricsOverride",
                &json!({}),
            );
        }
        if self.media {
            let _ = send(
                &self.host,
                "Emulation.setEmulatedMedia",
                &json!({"features":[]}),
            );
        }
        let _ = send(&self.host, "Page.disable", &json!({}));
    }
}
