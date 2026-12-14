//! Single-page, newline-delimited remote browser. Only the main thread touches CEF.
use super::{BrowserOptions, bridge, codec::Encoder, surface};
use anyhow::{Context, Result, ensure};
use cef::{ImplBrowser, ImplBrowserHost, ImplFrame};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(10);
const MAX_REQUEST: usize = 256 * 1024;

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

fn web_url(url: &str) -> bool {
    url.len() <= 8192
        && super::policy::allowed_navigation(url)
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && gpui::http_client::Url::parse(url).is_ok_and(|parsed| {
            parsed.has_host() && parsed.username().is_empty() && parsed.password().is_none()
        })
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
            web_url(url) || (request.op == Op::Open && url == "about:blank"),
            "invalid browser URL"
        );
    }
    ensure!(request.events.len() <= 256, "too many browser events");
    for event in &request.events {
        match event {
            Event::Navigate { url } => ensure!(web_url(url), "invalid navigation URL"),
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

fn listeners() -> Result<Value> {
    let mut child = Command::new("ss")
        .args(["-H", "-ltnp"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut bytes = Vec::new();
    const LIMIT: u64 = 256 * 1024;
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(LIMIT)
        .read_to_end(&mut bytes);
    let status = child.wait()?;
    ensure!(
        read? == LIMIT as usize || status.success(),
        "cannot read TCP listeners"
    );
    Ok(json!({"listeners": String::from_utf8_lossy(&bytes)}))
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

struct Page {
    browser: cef::Browser,
    shared: Arc<bridge::Callbacks>,
    url: String,
    size: (u32, u32),
    encoder: Encoder,
    previous: Vec<u8>,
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
            browser,
            shared,
            url: url.into(),
            size: (request.width, request.height),
            encoder: Encoder::new(request.width, request.height)?,
            previous: Vec::new(),
            _runtime: runtime,
            _profile: profile,
        })
    }

    fn update(&mut self, request: Request) -> Result<Value> {
        ensure!(
            !self.shared.closed.load(Ordering::Acquire),
            "browser closed"
        );
        let host = self.browser.host().context("browser host unavailable")?;
        if request.hidden != self.shared.hidden.swap(request.hidden, Ordering::AcqRel) {
            host.was_hidden(i32::from(request.hidden));
            host.set_focus(i32::from(!request.hidden));
        }
        if request.hidden {
            return Ok(self.metadata());
        }
        let size = (request.width, request.height);
        if size != self.size {
            self.encoder = Encoder::new(request.width, request.height)?;
            self.size = size;
            self.previous.clear();
            *self.shared.geometry.lock().unwrap() = request.geometry();
            host.notify_screen_info_changed();
            host.was_resized();
        }
        for event in request.events {
            self.dispatch(&host, event)?;
        }
        super::pump_engine();
        if let Some(frame) = self.browser.main_frame() {
            let current = cef::CefString::from(&frame.url()).to_string();
            if web_url(&current) {
                self.url = current;
            }
        }
        let mut response = self.metadata();
        if let Some(frame) = self.shared.mailbox.take()
            && (frame.width, frame.height) == size
            && frame.bgra != self.previous
        {
            let h264 = self.encoder.encode(&frame.bgra)?;
            ensure!(h264.len() <= 4 * 1024 * 1024, "video packet too large");
            response["h264"] = Value::String(h264);
            self.previous = frame.bgra;
        }
        Ok(response)
    }

    fn metadata(&self) -> Value {
        let status = self.shared.status.lock().unwrap();
        json!({
            "url": self.url, "title": status.title, "page_error": status.error,
            "loading": status.loading, "can_back": status.can_back, "can_forward": status.can_forward,
            "width": self.size.0, "height": self.size.1,
        })
    }

    fn dispatch(&mut self, host: &cef::BrowserHost, event: Event) -> Result<()> {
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
                            .map_or_else(|| json!({}), |page| page.metadata()));
                    }
                    Op::Open => {
                        ensure!(!opened, "browser already opened");
                        let url = request.url.as_deref().context("missing browser URL")?;
                        opened = true;
                        if url == "about:blank" {
                            return listeners();
                        }
                        page = Some(Page::open(&request, url)?);
                    }
                    Op::Poll => {}
                }
                page.as_mut().context("no open page")?.update(request)
            })
            .unwrap_or_else(|error| {
                let mut response = page.as_ref().map_or_else(|| json!({}), Page::metadata);
                response["error"] = Value::String(error.to_string());
                response
            });
        serde_json::to_writer(&mut output, &response)?;
        output.write_all(b"\n")?;
        output.flush()?;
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
