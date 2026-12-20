//! Single-page browser worker. Only the main thread touches CEF.
use super::{BrowserOptions, automation::Engine, bridge, surface};
use anyhow::{Context, Result, ensure};
use cef::{ImplBrowser, ImplBrowserHost, ImplFrame};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(10);
const MAX_REQUEST: usize = 256 * 1024;
const MAX_REPLY: usize = 4 * 1024 * 1024 + MAX_REQUEST;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Open,
    Poll,
    Close,
}

#[derive(Deserialize)]
struct Request {
    op: Op,
    width: u32,
    height: u32,
    url: Option<String>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    events: Vec<Event>,
    automation: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Event {
    Navigate {
        url: String,
    },
    Back,
    Forward,
    Reload,
    Stop,
    Move(Pointer),
    Down(Pointer),
    Up(Pointer),
    Wheel(Pointer),
    Key {
        key: String,
        text: Option<String>,
        modifiers: u32,
        down: bool,
    },
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Deserialize)]
struct Pointer {
    x: i32,
    y: i32,
    modifiers: u32,
    #[serde(default)]
    button: Button,
    #[serde(default)]
    dx: i32,
    #[serde(default)]
    dy: i32,
}

fn check_origin(url: &str, origin: &str) -> Result<()> {
    ensure!(
        super::web_origin(url)? == origin,
        "remote browser origin mismatch"
    );
    Ok(())
}

fn authorize<'a>(current: &str, request: &'a Value) -> Result<&'a str> {
    let origin = request["origin"]
        .as_str()
        .context("missing automation origin")?;
    check_origin(current, origin)?;
    let op = request["op"]
        .as_str()
        .context("missing automation operation")?;
    ensure!(
        op != "upload"
            && [
                "path",
                "paths",
                "credentials",
                "username",
                "password",
                "headers",
                "authorization",
                "cookie"
            ]
            .iter()
            .all(|field| request.get(*field).is_none()),
        "remote file access and credentials are not allowed"
    );
    if op == "navigate" || request.get("url").is_some() {
        check_origin(
            request["url"].as_str().context("missing automation URL")?,
            origin,
        )?;
    }
    Ok(origin)
}

fn parse(line: &[u8]) -> Result<Request> {
    let request: Request =
        serde_json::from_slice(line).map_err(|_| anyhow::anyhow!("invalid browser request"))?;
    ensure!(
        (2..=1920).contains(&request.width)
            && (2..=1080).contains(&request.height)
            && request.width.is_multiple_of(2)
            && request.height.is_multiple_of(2),
        "invalid browser dimensions"
    );
    if let Some(url) = &request.url {
        ensure!(
            super::web_origin(url).is_ok() || (request.op == Op::Open && url == "about:blank"),
            "invalid browser URL"
        );
    }
    if let Some(action) = &request.automation {
        ensure!(
            request.op == Op::Poll
                && request.events.is_empty()
                && (action.is_object() || action == "poll" || action == "cancel"),
            "invalid automation poll"
        );
    }
    ensure!(request.events.len() <= 256, "too many browser events");
    for event in &request.events {
        match event {
            Event::Navigate { url } => {
                ensure!(super::web_origin(url).is_ok(), "invalid navigation URL")
            }
            Event::Key { key, text, .. } => ensure!(
                key.len() <= 64 && text.as_ref().is_none_or(|s| s.len() <= 4096),
                "oversized key event"
            ),
            _ => {}
        }
    }
    Ok(request)
}

fn read_request(reader: &mut impl BufRead) -> io::Result<Option<Result<Request>>> {
    let mut line = Vec::new();
    let count = reader
        .by_ref()
        .take((MAX_REQUEST + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_REQUEST && line.last() != Some(&b'\n') {
        reader.skip_until(b'\n')?;
        return Ok(Some(Err(anyhow::anyhow!("browser request too large"))));
    }
    Ok(Some(parse(&line)))
}

struct Profile(PathBuf);
impl Profile {
    fn new() -> Result<Self> {
        let id = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let path = std::env::temp_dir().join(format!("herdr-browser-{}", id.trim()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove temporary browser profile: {error}");
        }
    }
}

struct Automation {
    epoch: u64,
    origin: String,
    engine: Engine,
}

impl Drop for Automation {
    fn drop(&mut self) {
        self.engine.cancel();
    }
}

fn automation_result(response: &mut Value, result: Result<Value>) {
    response["automation"] = match result {
        Ok(value) if value.is_object() => value,
        Ok(value) => json!({"value":value}),
        Err(error) => json!({"error":error.to_string()}),
    };
    // The metadata limit includes its trailing newline, not paint bytes.
    if !serde_json::to_vec(response).is_ok_and(|bytes| bytes.len() < MAX_REPLY) {
        response["automation"] = json!({"error":"Remote automation result too large"});
    }
}

struct Reply {
    metadata: Value,
    pixels: Option<Arc<Vec<u8>>>,
}

impl From<Value> for Reply {
    fn from(metadata: Value) -> Self {
        Self {
            metadata,
            pixels: None,
        }
    }
}

impl Reply {
    fn write(mut self, output: &mut impl Write) -> Result<()> {
        if let Some(pixels) = &self.pixels {
            self.metadata["pixels"] = json!(pixels.len());
        }
        let metadata = serde_json::to_vec(&self.metadata)?;
        ensure!(metadata.len() < MAX_REPLY, "browser reply too large");
        output.write_all(&metadata)?;
        output.write_all(b"\n")?;
        if let Some(pixels) = self.pixels {
            output.write_all(&pixels)?;
        }
        output.flush()?;
        Ok(())
    }
}

struct Page {
    automation: Option<Automation>,
    browser: cef::Browser,
    shared: Arc<bridge::Callbacks>,
    url: String,
    size: (u32, u32),
    previous: Option<Arc<Vec<u8>>>,
    // Drop CEF handles before shutdown, and shut down before removing the profile.
    _runtime: super::Runtime,
    _profile: Profile,
}

impl Page {
    fn open(request: &Request, url: &str) -> Result<Self> {
        let profile = Profile::new()?;
        let runtime = super::initialize_at(profile.0.clone())?;
        let options = BrowserOptions {
            workspace: "worker".into(),
            pane: "worker".into(),
            url: url.into(),
            tabs: Default::default(),
            profile_root: profile.0.clone(),
            remote: false,
            remote_core: None,
            remote_machine: None,
        };
        let mut callbacks = bridge::Callbacks::default();
        callbacks.skip_favicons = true;
        let shared = Arc::new(callbacks);
        *shared.geometry.lock().unwrap() = request.geometry();
        let started = Instant::now();
        let browser = loop {
            if let Some(browser) = super::create_page(&options, shared.clone(), url)? {
                break browser;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "browser startup timed out"
            );
            super::pump_engine();
            std::thread::sleep(TICK);
        };
        browser
            .host()
            .context("browser host unavailable")?
            .set_focus(1);
        Ok(Self {
            automation: None,
            browser,
            shared,
            url: url.into(),
            size: (request.width, request.height),
            previous: None,
            _runtime: runtime,
            _profile: profile,
        })
    }

    fn update(&mut self, request: Request) -> Result<Reply> {
        ensure!(
            !self.shared.closed.load(Ordering::Acquire),
            "browser closed"
        );
        let host = self.browser.host().context("browser host unavailable")?;
        if request
            .automation
            .as_ref()
            .is_some_and(|action| action == "cancel")
        {
            self.automation = None;
            return Ok(self.metadata().into());
        }
        if request.hidden != self.shared.hidden.swap(request.hidden, Ordering::AcqRel) {
            host.was_hidden(i32::from(request.hidden));
            host.set_focus(i32::from(!request.hidden));
            self.previous = None;
        }
        let size = (request.width, request.height);
        if !request.hidden && size != self.size {
            self.size = size;
            self.previous = None;
            *self.shared.geometry.lock().unwrap() = request.geometry();
            host.notify_screen_info_changed();
            host.was_resized();
        }
        if !request.hidden {
            for event in request.events {
                self.dispatch(&host, event)?;
            }
        }
        super::pump_engine();
        let current = self.live_url();
        if super::web_origin(&current).is_ok() {
            self.url.clone_from(&current);
        }
        let result = request
            .automation
            .map(|action| self.automate(&host, &current, action));
        let mut response = self.metadata();
        match result.map(Result::transpose) {
            Some(Some(result)) => {
                // Keep completed automation replies separate from paint payloads.
                automation_result(&mut response, result);
                return Ok(response.into());
            }
            Some(None) => response["automation"] = json!("pending"),
            None => {}
        }
        let mut reply = Reply::from(response);
        if self.shared.certificate_blocked() {
            drop(self.shared.mailbox.take());
            self.previous = None;
        } else if !request.hidden
            && let Some(frame) = self.shared.mailbox.take()
            && (frame.width, frame.height) == size
            && self.previous.as_deref() != Some(&frame.bgra)
        {
            let pixels = Arc::new(frame.bgra);
            self.previous = Some(pixels.clone());
            reply.pixels = Some(pixels);
        }
        Ok(reply)
    }

    // Never authorize against self.url: it can still name the last safe page.
    fn live_url(&mut self) -> String {
        if self.shared.certificate_blocked() {
            self.automation = None;
            return String::new();
        }
        let current = self
            .browser
            .main_frame()
            .map(|frame| cef::CefString::from(&frame.url()).to_string())
            .unwrap_or_default();
        if self
            .automation
            .as_ref()
            .is_some_and(|active| active.epoch != self.shared.status.lock().unwrap().origin_epoch || check_origin(&current, &active.origin).is_err())
        {
            self.automation = None;
        }
        current
    }

    fn automate(
        &mut self,
        host: &cef::BrowserHost,
        current: &str,
        request: Value,
    ) -> Result<Option<Value>> {
        if request == "poll" {
            let active = self
                .automation
                .as_mut()
                .context("Remote automation ended or origin changed")?;
            return active.engine.poll().transpose();
        }
        let origin = authorize(current, &request)?;
        let epoch = self.shared.status.lock().unwrap().origin_epoch;
        ensure!(epoch != 0 && request["origin_epoch"] == epoch, "Browser origin changed; reattach");
        let event = match request["op"].as_str() {
            Some("navigate") => Event::Navigate {
                url: request["url"]
                    .as_str()
                    .context("missing automation URL")?
                    .into(),
            },
            Some("back") => Event::Back,
            Some("forward") => Event::Forward,
            Some("reload") => Event::Reload,
            Some("stop") => Event::Stop,
            _ => {
                let active = match &mut self.automation {
                    Some(active) => active,
                    None => self.automation.insert(Automation {
                        epoch,
                        origin: origin.into(),
                        engine: Engine::new(host.clone())?,
                    }),
                };
                active.engine.start(request)?;
                return Ok(None);
            }
        };
        self.dispatch(host, event)?;
        Ok(Some(json!({"dispatched":true})))
    }

    fn metadata(&self) -> Value {
        let status = self.shared.status.lock().unwrap();
        json!({
            "url": self.url, "title": status.title, "page_error": status.error,
            "certificate_error": status.certificate_error,
            "origin_epoch": if status.certificate_error { 0 } else { status.origin_epoch },
            "loading": status.loading, "can_back": status.can_back, "can_forward": status.can_forward,
            "width": self.size.0, "height": self.size.1,
        })
    }

    fn dispatch(&mut self, host: &cef::BrowserHost, event: Event) -> Result<()> {
        if self.shared.certificate_blocked()
            && !matches!(event, Event::Navigate { .. } | Event::Back | Event::Forward | Event::Reload | Event::Stop)
        {
            return Ok(());
        }
        match event {
            Event::Navigate { url } => {
                self.browser
                    .main_frame()
                    .context("browser frame unavailable")?
                    .load_url(Some(&url.as_str().into()));
                self.url = url;
            }
            Event::Back => self.browser.go_back(),
            Event::Forward => self.browser.go_forward(),
            Event::Reload => self.browser.reload(),
            Event::Stop => self.browser.stop_load(),
            Event::Move(pointer) => host.send_mouse_move_event(Some(&pointer.mouse()), 0),
            Event::Wheel(pointer) => {
                host.send_mouse_wheel_event(Some(&pointer.mouse()), pointer.dx, pointer.dy)
            }
            Event::Down(ref pointer) | Event::Up(ref pointer) => {
                let button = match pointer.button {
                    Button::Left => cef::MouseButtonType::LEFT,
                    Button::Right => cef::MouseButtonType::RIGHT,
                    Button::Middle => cef::MouseButtonType::MIDDLE,
                };
                host.send_mouse_click_event(
                    Some(&pointer.mouse()),
                    button,
                    i32::from(matches!(event, Event::Up(_))),
                    1,
                );
            }
            Event::Key {
                key,
                text,
                modifiers,
                down,
            } => {
                if let Some(code) = surface::logical_key(&key) {
                    host.send_key_event(Some(&cef::KeyEvent {
                        type_: if down {
                            cef::KeyEventType::RAWKEYDOWN
                        } else {
                            cef::KeyEventType::KEYUP
                        },
                        windows_key_code: code,
                        modifiers,
                        ..Default::default()
                    }));
                }
                // Match the pane: Ctrl, Alt and platform shortcuts aren't typed text.
                if down
                    && modifiers & (4 | 8 | 128) == 0
                    && let Some(text) = text
                {
                    bridge::text(host, &text);
                }
            }
        }
        Ok(())
    }
}

impl Pointer {
    fn mouse(&self) -> cef::MouseEvent {
        cef::MouseEvent {
            x: self.x,
            y: self.y,
            modifiers: self.modifiers,
        }
    }
}
impl Request {
    fn geometry(&self) -> surface::Geometry {
        surface::Geometry {
            width: self.width as i32,
            height: self.height as i32,
            scale: 1.0,
        }
    }
}

pub(crate) fn run() -> Result<()> {
    ensure!(
        std::env::var_os("HERDR_BROWSER_LOCAL_RENDER").is_some_and(|value| value == "1"),
        "browser worker requires HERDR_BROWSER_LOCAL_RENDER=1"
    );
    super::safe_environment()?;
    // Keep pumping during idle periods and partial lines, with no request backlog.
    let (sender, receiver) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("browser-input".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            while let Ok(Some(request)) = read_request(&mut input) {
                if sender.send(request).is_err() {
                    break;
                }
            }
        })?;
    let mut output = io::stdout().lock();
    let mut page: Option<Page> = None;
    let mut opened = false;
    loop {
        let request = match receiver.recv_timeout(TICK) {
            Ok(request) => request,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                super::pump_engine();
                if let Some(page) = &mut page
                    && page.automation.is_some()
                {
                    page.live_url();
                }
                continue;
            }
        };
        let close = request.as_ref().is_ok_and(|r| r.op == Op::Close);
        let response = request
            .and_then(|request| {
                match request.op {
                    Op::Close => {
                        // The parent may terminate us as soon as it reads the reply.
                        return Ok(page
                            .take()
                            .map_or_else(|| json!({}), |page| page.metadata())
                            .into());
                    }
                    Op::Open => {
                        ensure!(!opened, "browser already opened");
                        let url = request.url.as_deref().context("missing browser URL")?;
                        opened = true;
                        page = Some(Page::open(&request, url)?);
                    }
                    Op::Poll => {}
                }
                page.as_mut().context("no open page")?.update(request)
            })
            .unwrap_or_else(|error| {
                let mut response = page.as_ref().map_or_else(|| json!({}), Page::metadata);
                response["error"] = Value::String(error.to_string());
                response.into()
            });
        response.write(&mut output)?;
        if close {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_automation() {
        let current = "https://example.org:443/page";
        let origin = "https://example.org";
        let mut request = json!({"op":"navigate","origin":origin,"url":"https://example.org/next"});
        assert!(authorize(current, &request).is_ok());
        for invalid in [
            "about:blank",
            "https://other.org",
            "https://example.org:8443",
            "https://user:pass@example.org/",
            "file:///tmp/private",
        ] {
            assert!(authorize(invalid, &request).is_err());
            request["url"] = json!(invalid);
            assert!(authorize(current, &request).is_err());
            request["url"] = json!(current);
        }
        for denied in [
            json!({"op":"snapshot"}),
            json!({"origin":origin,"op":"upload"}),
            json!({"origin":origin,"op":"screenshot","path":"/tmp/private"}),
        ] {
            assert!(authorize(current, &denied).is_err());
        }
    }

    #[test]
    fn rejects_invalid_dimensions_and_urls() {
        for line in [
            r#"{"op":"open","width":0,"height":2,"url":"https://example.org"}"#,
            r#"{"op":"poll","width":1921,"height":1080}"#,
            r#"{"op":"poll","width":2,"height":3}"#,
            r#"{"op":"open","width":2,"height":2,"url":"file:///tmp"}"#,
            r#"{"op":"poll","width":2,"height":2,"events":[{"type":"navigate","url":"https://"}]}"#,
            r#"{"op":"poll","width":2,"height":2,"events":[{"type":"navigate","url":"javascript:alert(1)"}]}"#,
        ] {
            assert!(parse(line.as_bytes()).is_err(), "{line}");
        }
        assert!(
            parse(br#"{"op":"open","width":1920,"height":1080,"url":"http://127.0.0.1:8080/"}"#)
                .is_ok()
        );
    }

    #[test]
    fn automation_poll_is_exclusive() {
        let mut poll = json!({"op":"poll","width":800,"height":600,"hidden":true,"automation":{"op":"reload","origin":"https://example.org"}});
        let parse_poll = |value: &Value| parse(value.to_string().as_bytes());
        assert!(parse_poll(&poll).is_ok());
        poll["automation"] = json!("unexpected");
        assert!(parse_poll(&poll).is_err());
        poll["automation"] = json!("poll");
        assert!(parse_poll(&poll).is_ok());
        poll["events"] = json!([{"type":"back"}]);
        assert!(parse_poll(&poll).is_err());
    }

    #[test]
    fn automation_results_are_bounded_objects() {
        let mut reply = json!({"title":"page"});
        automation_result(&mut reply, Ok(json!("pending")));
        assert_eq!(reply["automation"], json!({"value":"pending"}));
        automation_result(&mut reply, Ok(json!({"data":"x".repeat(MAX_REPLY)})));
        assert!(reply["automation"]["error"].is_string());
        assert!(reply.get("error").is_none());
        assert_eq!(reply["title"], "page");
    }

    #[test]
    fn local_paint_is_raw_and_exactly_framed() -> Result<()> {
        let bgra = [0, b'\n', 255, b'{'].repeat(4);
        let metadata = json!({"width":2,"height":2,"title":"line\nbreak"});
        let painted = Reply {
            metadata: metadata.clone(),
            pixels: Some(Arc::new(bgra.clone())),
        };
        let mut output = Vec::new();
        painted.write(&mut output)?;
        Reply::from(metadata.clone()).write(&mut output)?;

        let mut input = output.as_slice();
        let mut line = String::new();
        input.read_line(&mut line)?;
        let mut expected = metadata.clone();
        expected["pixels"] = json!(bgra.len());
        assert_eq!(serde_json::from_str::<Value>(&line)?, expected);
        let mut pixels = vec![0; bgra.len()];
        input.read_exact(&mut pixels)?;
        assert_eq!(pixels, bgra);
        line.clear();
        input.read_line(&mut line)?;
        assert_eq!(serde_json::from_str::<Value>(&line)?, metadata);
        assert!(input.is_empty());
        Ok(())
    }

    #[test]
    fn oversized_metadata_is_rejected_before_writing() {
        let mut output = Vec::new();
        let reply = Reply::from(json!({"title":"x".repeat(MAX_REPLY)}));
        assert!(reply.write(&mut output).is_err());
        assert!(output.is_empty());
    }

    #[test]
    fn oversized_line_preserves_next_request() {
        let mut input = vec![b'x'; MAX_REQUEST + 1];
        input.extend_from_slice(b"\n{\"op\":\"close\",\"width\":800,\"height\":600}\n");
        let mut reader = input.as_slice();
        assert!(read_request(&mut reader).unwrap().unwrap().is_err());
        assert!(matches!(
            read_request(&mut reader),
            Ok(Some(Ok(Request { op: Op::Close, .. })))
        ));
        assert!(read_request(&mut reader).unwrap().is_none());
    }
}
