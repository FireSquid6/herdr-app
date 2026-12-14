use super::{BrowserEvent, BrowserOptions, BrowserPane, key_modifiers};
use crate::{browser::codec::Decoder, hc::Core};
use anyhow::{Result, anyhow, ensure};
use gpui::{Context, Keystroke, MouseButton, Pixels, Point, Window};
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::{Arc, mpsc},
};

#[derive(Clone)]
pub(super) struct Route {
    core: Arc<Core>,
    machine: String,
}

impl Route {
    pub(super) fn new(options: &BrowserOptions) -> Result<Self> {
        let Some((core, machine)) = options
            .remote_core
            .as_ref()
            .zip(options.remote_machine.as_ref())
        else {
            return Err(anyhow!("Remote browser route unavailable"));
        };
        ensure!(!machine.trim().is_empty(), "Missing remote machine ID");
        Ok(Self {
            core: core.clone(),
            machine: machine.clone(),
        })
    }

    fn exchange(&self, session: &str, request: Value) -> Result<Value> {
        let response = self.core.call_timeout(
            "browser.exchange",
            json!({"on": self.machine, "session":session, "request":request}),
            std::time::Duration::from_secs(20),
        )?;
        if let Some(error) = response["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(anyhow!("{error}"));
        }
        Ok(response)
    }

    fn close(&self, session: &str) {
        if let Err(error) = self.exchange(session, json!({"op":"close","width":800,"height":600})) {
            tracing::warn!(%error, "remote browser close failed");
        }
    }

    pub(super) fn listeners(&self) -> Result<String> {
        let session = session_id()?;
        let response = self.exchange(
            &session,
            json!({"op":"open","width":800,"height":600,"url":"about:blank"}),
        );
        self.close(&session);
        response?["listeners"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("No remote listener list"))
    }
}

fn session_id() -> Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[derive(serde::Deserialize)]
struct Update {
    title: String,
    url: String,
    width: u32,
    height: u32,
    h264: Option<String>,
    page_error: Option<String>,
    #[serde(default)]
    loading: bool,
    #[serde(default)]
    can_back: bool,
    #[serde(default)]
    can_forward: bool,
    #[serde(skip)]
    pixels: Option<Vec<u8>>,
}

impl Update {
    fn decode(reply: Value, decoder: &mut Option<((u32, u32), Decoder)>) -> Result<Self> {
        let mut update: Self = serde_json::from_value(reply)?;
        let size = (update.width, update.height);
        ensure!(
            dimensions(update.width as f32, update.height as f32) == size,
            "Invalid remote browser dimensions"
        );
        ensure!(
            crate::browser::policy::allowed_navigation(&update.url),
            "Invalid remote browser URL"
        );
        if let Some(data) = update.h264.take() {
            if !matches!(decoder, Some((current, _)) if *current == size) {
                *decoder = Some((size, Decoder::new(update.width, update.height)?));
            }
            update.pixels = Some(decoder.as_mut().unwrap().1.decode(&data)?);
        }
        Ok(update)
    }
}

fn dimensions(width: f32, height: f32) -> (u32, u32) {
    let scale = (1920. / width).min(1080. / height).min(1.);
    (
        (width * scale).clamp(2., 1920.) as u32 & !1,
        (height * scale).clamp(2., 1080.) as u32 & !1,
    )
}

// Each tab owns one worker. Dropping its sender queues close *after* any in-flight RPC.
pub(super) struct Viewer {
    requests: mpsc::Sender<Value>,
    replies: mpsc::Receiver<Result<Update>>,
    events: Vec<Value>,
}

impl Viewer {
    fn open(route: Route, url: &str, width: u32, height: u32) -> Result<Self> {
        let session = session_id()?;
        let (requests, incoming) = mpsc::channel();
        let (send, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("remote-browser".into())
            .spawn(move || {
                let mut decoder = None;
                loop {
                    // No polls while hidden. Suspend OSR and keep the tab's lease alive.
                    let request = match incoming.recv_timeout(std::time::Duration::from_secs(20)) {
                        Ok(request) => request,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let pause =
                                json!({"op":"poll","width":width,"height":height,"hidden":true});
                            if let Err(error) = route.exchange(&session, pause) {
                                let _ = send.send(Err(error));
                                break;
                            }
                            continue;
                        }
                    };
                    let update = route
                        .exchange(&session, request)
                        .and_then(|reply| Update::decode(reply, &mut decoder));
                    let failed = update.is_err();
                    if send.send(update).is_err() || failed {
                        break;
                    }
                }
                route.close(&session);
            })?;
        requests.send(json!({"op":"open","width":width,"height":height,"url":url}))?;
        Ok(Self {
            requests,
            replies,
            events: Vec::new(),
        })
    }

    pub(super) fn event(&mut self, event: Value) {
        if event["type"] == "move" && self.events.last().is_some_and(|e| e["type"] == "move") {
            self.events.pop();
        }
        if self.events.len() < 1024 {
            self.events.push(event);
        }
    }

    fn poll(&mut self, width: u32, height: u32) -> Result<Option<Update>> {
        let mut update = match self.replies.try_recv() {
            Ok(reply) => Some(reply?),
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => return Err(anyhow!("Remote viewer stopped")),
        };
        if self.events.iter().any(|e| e["type"] == "navigate") {
            update = None;
        }
        // The worker accepts at most 256 events per request.
        let events: Vec<_> = self.events.drain(..self.events.len().min(256)).collect();
        self.requests
            .send(json!({"op":"poll","width":width,"height":height,"events":events}))?;
        Ok(update)
    }
}
impl BrowserPane {
    pub(super) fn remote_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.url == "about:blank" || self.error.is_some() {
            return;
        }
        let size = self.surface.borrow().bounds.size;
        if size.width <= gpui::px(0.) || size.height <= gpui::px(0.) {
            return;
        }
        let (width, height) = dimensions(size.width.into(), size.height.into());
        let result = match &mut self.viewer {
            Some(viewer) => viewer.poll(width, height),
            None => Route::new(&self.options)
                .and_then(|route| Viewer::open(route, &self.url, width, height))
                .map(|viewer| {
                    self.viewer = Some(viewer);
                    self.status.loading = true;
                    self.refresh_chrome(cx);
                    None
                }),
        };
        let mut update = match result {
            Ok(None) => return,
            Ok(Some(update)) => update,
            Err(error) => {
                self.viewer = None;
                self.status.loading = false;
                self.error = Some(format!(
                    "Remote browser disconnected: {error:#}. Reload to retry."
                ));
                self.refresh_chrome(cx);
                self.page_view.update(cx, |_, cx| cx.notify());
                cx.notify();
                return;
            }
        };
        let navigated = update.url != self.url;
        let changed = navigated
            || self.status.loading != update.loading
            || self.status.title != update.title
            || self.status.error != update.page_error
            || self.status.can_back != update.can_back
            || self.status.can_forward != update.can_forward;
        self.status.loading = update.loading;
        self.status.can_back = update.can_back;
        self.status.can_forward = update.can_forward;
        self.status.error = update.page_error;
        self.status.title = update.title;
        if navigated {
            self.url = update.url;
            if let Some(tab) = self
                .tabs
                .items
                .iter_mut()
                .find(|t| t.id == self.tabs.selected)
            {
                tab.url = self.url.clone();
            }
            cx.emit(BrowserEvent::Navigated {
                tab: self.tabs.selected.clone(),
                url: self.url.clone(),
            });
            if self.url == "about:blank" {
                self.viewer = None;
                self.page_view.update(cx, |_, cx| cx.notify());
            }
        }
        let painted = update.pixels.is_some();
        if let Some(pixels) = update.pixels.take() {
            self.upload(update.width, update.height, pixels, window, cx);
        }
        if changed {
            self.refresh_chrome(cx);
            if navigated {
                crate::mods::deliver_command_to(self.chrome_copy, "navigated");
            }
            cx.notify();
        } else if painted {
            self.publish_chrome();
        }
    }

    pub(super) fn remote_command(&mut self, command: &str) {
        if let Some(viewer) = &mut self.viewer {
            viewer.event(json!({"type":command}));
        }
    }

    pub(super) fn remote_key(&mut self, key: &Keystroke, down: bool) {
        if let Some(viewer) = &mut self.viewer {
            let mut event = json!({
                "type":"key", "down":down, "key":key.key,
                "modifiers":key_modifiers(&key.modifiers),
            });
            if down && !key.modifiers.control && !key.modifiers.platform && !key.modifiers.alt {
                if let Some(text) = &key.key_char {
                    event["text"] = json!(text);
                }
            }
            viewer.event(event);
        }
    }

    pub(super) fn remote_pointer(
        &mut self,
        kind: &str,
        point: Point<Pixels>,
        modifiers: u32,
        button: Option<MouseButton>,
        delta: Option<Point<Pixels>>,
    ) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let bounds = self.surface.borrow().bounds;
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if w <= 0. || h <= 0. {
            return;
        }
        let (width, height) = dimensions(w, h);
        let x = (f32::from(point.x - bounds.origin.x) * width as f32 / w) as i32;
        let y = (f32::from(point.y - bounds.origin.y) * height as f32 / h) as i32;
        let mut event = json!({"type":kind,"x":x,"y":y,"modifiers":modifiers});
        if let Some(button) = button {
            event["button"] = json!(match button {
                MouseButton::Left => "left",
                MouseButton::Right => "right",
                MouseButton::Middle => "middle",
                _ => return,
            });
        }
        if let Some(delta) = delta {
            event["dx"] = json!(f32::from(delta.x) as i32);
            event["dy"] = json!(f32::from(delta.y) as i32);
        }
        viewer.event(event);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn tabs_open_only_when_visible_and_close_independently(cx: &mut gpui::TestAppContext) {
        use gpui::{px, size};
        use std::time::Duration;
        cx.update(herdr_shell::init);
        let runtime = herdr_shell::ShellRuntime::new_isolated_with_components(
            crate::browser_chrome::components(),
        )
        .unwrap();
        let (send, calls) = mpsc::channel();
        let core = crate::hc::with_test_rpc(move |rpc| {
            let params = &rpc["params"];
            send.send(params.clone()).unwrap();
            Some(Ok(
                json!({"url":params["request"]["url"],"title":"Page","width":1920,"height":1080}),
            ))
        });
        let options = BrowserOptions {
            workspace: "remote".into(),
            pane: "viewer".into(),
            url: "https://first.test".into(),
            tabs: Default::default(),
            profile_root: Default::default(),
            remote: true,
            remote_core: Some(core),
            remote_machine: Some("peer".into()),
        };
        let (view, cx) =
            cx.add_window_view(|window, cx| BrowserPane::new(options, runtime, window, cx));
        view.update_in(cx, |pane, window, cx| {
            let next = || calls.recv_timeout(Duration::from_secs(3)).unwrap();
            let mut sessions = Vec::new();
            for id in ["initial", "second"] {
                if id == "second" {
                    let mut tabs = pane.tabs.clone();
                    tabs.insert(id.into(), "https://second.test".into());
                    pane.sync_tabs(tabs, "https://second.test", window, cx);
                }
                pane.surface.borrow_mut().bounds.size = size(px(3840.), px(2160.));
                pane.set_visible(false, window, cx);
                pane.tick(window, cx);
                assert!(pane.viewer.is_none());
                pane.set_visible(true, window, cx);
                pane.tick(window, cx);
                let open = next();
                assert_eq!(open["on"], "peer");
                assert_eq!(
                    open["request"],
                    json!({"op":"open","url":pane.current_url(),"width":1920,"height":1080})
                );
                assert!(pane.browser.is_none());
                sessions.push(open["session"].clone());
            }
            assert_ne!(sessions[0], sessions[1]);
            pane.close(window, cx);
            for _ in 0..2 {
                let close = next();
                assert_eq!(close["request"]["op"], "close");
                sessions.retain(|id| *id != close["session"]);
            }
            assert!(sessions.is_empty());
        });
    }

    #[test]
    fn home_closes_each_failed_scan() {
        let (send, calls) = mpsc::channel();
        let core = crate::hc::with_test_rpc(move |rpc| {
            send.send(rpc).unwrap();
            Some(Ok(json!({"error":"offline"})))
        });
        let route = Route {
            core,
            machine: "machine-id".into(),
        };
        let mut last = String::new();
        for _ in 0..2 {
            assert!(
                route
                    .listeners()
                    .unwrap_err()
                    .to_string()
                    .contains("offline")
            );
            let open = calls.try_recv().unwrap();
            let close = calls.try_recv().unwrap();
            assert_eq!(open["method"], "browser.exchange");
            let params = &open["params"];
            let session = params["session"].as_str().unwrap();
            assert_eq!(session.len(), 32);
            assert!(
                session
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert_ne!(last, session);
            last = session.into();
            assert_eq!(params["on"], "machine-id");
            assert_eq!(params["request"]["op"], "open");
            assert_eq!(params["request"]["url"], "about:blank");
            assert_eq!(close["params"]["session"], session);
            assert_eq!(close["params"]["request"]["op"], "close");
        }
    }
}
