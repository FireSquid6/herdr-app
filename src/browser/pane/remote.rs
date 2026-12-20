use super::{BrowserEvent, BrowserOptions, BrowserPane, key_modifiers};
use crate::hc::Core;
use anyhow::{Result, anyhow, ensure};
use gpui::{Context, Keystroke, MouseButton, Pixels, Point, Window};
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::{Arc, mpsc},
};

mod sandbox;

#[derive(Clone)]
pub(super) struct Route {
    core: Arc<Core>,
    machine: crate::mirror_sync::BrowserDestination,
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
        ensure!(!machine.id.trim().is_empty(), "Missing remote machine ID");
        let supports = |name: &str| {
            core.hello["features"]
                .as_array()
                .is_some_and(|features| features.iter().any(|feature| feature == name))
        };
        ensure!(
            supports("browser_tcp_v1") && (!machine.ssh || supports("browser_ssh_routing_v1")),
            "The local Core lacks browser TCP routing. Start a matching fork build."
        );
        Ok(Self {
            core: core.clone(),
            machine: machine.clone(),
        })
    }

    fn exchange(&self, session: &str, request: Value) -> Result<Value> {
        let mut params = json!({"on": self.machine.id, "session":session, "request":request});
        if self.machine.ssh {
            params["transport"] = "ssh".into();
        }
        let response = self.core.call_timeout(
            "browser.exchange",
            params,
            std::time::Duration::from_secs(20),
        )?;
        if let Some(error) = response["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(anyhow!("{error}"));
        }
        Ok(response)
    }

    fn session<T>(&self, listeners: bool, run: impl FnOnce(&str, Value) -> Result<T>) -> Result<T> {
        let session = session_id()?;
        let mut open = json!({"op":"open", "protocol":"tcp-v1"});
        if listeners {
            open["listeners"] = true.into();
        }
        let result = self.exchange(&session, open).and_then(|reply| {
            ensure!(
                reply["protocol"] == "tcp-v1",
                "Destination does not support browser TCP forwarding"
            );
            run(&session, reply)
        });
        if let Err(error) = self.exchange(&session, json!({"op":"close"})) {
            tracing::warn!(%error, "browser tunnel close failed");
        }
        result
    }

    pub(super) fn listeners(&self) -> Result<String> {
        self.session(true, |_, reply| {
            reply["listeners"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("No remote listener list"))
        })
    }
}

fn session_id() -> Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[derive(serde::Deserialize)]
struct Update {
    #[serde(default)]
    origin_epoch: u64,
    #[serde(default)]
    automation: Value,
    title: String,
    url: String,
    width: u32,
    height: u32,
    #[serde(default, rename = "pixels")]
    byte_count: usize,
    page_error: Option<String>,
    #[serde(default)]
    certificate_error: bool,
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
    fn decode(reply: Value, frames: &mut impl Read, destination: &str) -> Result<Self> {
        ensure!(
            reply.get("h264").is_none(),
            "Unexpected legacy browser video"
        );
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
        if update.certificate_error
            && let Some(error) = &mut update.page_error
        {
            *error = format!("Via {destination} (TLS checked locally): {error}");
        }
        if update.byte_count != 0 {
            ensure!(
                !update.certificate_error && update.byte_count == (size.0 * size.1 * 4) as usize,
                "Invalid local browser frame length"
            );
            let mut pixels = vec![0; update.byte_count];
            frames.read_exact(&mut pixels)?;
            update.pixels = Some(pixels);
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

struct Automation {
    // Exactly one exchange is in flight. None means its reply belongs to us.
    request: Option<Value>,
    reply: mpsc::Sender<Value>,
}

enum Local {
    Request(Value),
    Hide,
    Stop,
}

// The view and the network pump can both end a tab, including while it is hidden.
pub(super) struct Viewer {
    pub(super) origin_epoch: u64,
    requests: Arc<mpsc::Sender<Local>>,
    replies: mpsc::Receiver<Result<Update>>,
    events: Vec<Value>,
    automation: Option<Automation>,
}

impl Viewer {
    fn open(route: Route, url: &str, width: u32, height: u32) -> Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let requests = Arc::new(requests);
        let owner = Arc::downgrade(&requests);
        requests.send(Local::Request(
            json!({"op":"open","width":width,"height":height,"url":url}),
        ))?;
        let (send, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("routed-browser".into())
            .spawn(move || {
                let result = route.session(false, |session, _| {
                    // The user may have closed or reassigned the tab during the handshake.
                    if owner.strong_count() == 0 {
                        return Ok(());
                    }
                    let (page, network) = sandbox::Page::launch()?;
                    let route = &route;
                    let errors = send.clone();
                    let stop = owner.clone();
                    std::thread::scope(|scope| -> Result<()> {
                        std::thread::Builder::new()
                            .name("browser-tcp".into())
                            .spawn_scoped(scope, move || {
                                if let Err(error) = sandbox::relay(route, session, network)
                                    && let Some(stop) = stop.upgrade()
                                {
                                    let _ = errors.send(Err(error));
                                    let _ = stop.send(Local::Stop);
                                }
                            })?;
                        page.serve(&route.machine.id, incoming, owner, &send)
                    })
                });
                if let Err(error) = result {
                    let _ = send.send(Err(error));
                }
            })?;
        Ok(Self {
            origin_epoch: 0,
            requests,
            replies,
            events: Vec::new(),
            automation: None,
        })
    }

    pub(super) fn hide(&self) {
        let _ = self.requests.send(Local::Hide);
    }

    pub(super) fn event(&mut self, event: Value) {
        if event["type"] == "move" && self.events.last().is_some_and(|e| e["type"] == "move") {
            self.events.pop();
        }
        if self.events.len() < 1024 {
            self.events.push(event);
        }
    }

    pub(super) fn automate(&mut self, request: Value, reply: mpsc::Sender<Value>) -> Result<()> {
        ensure!(self.automation.is_none(), "Remote browser automation busy");
        // Reserve space for the poll envelope. Never batch a command with UI events.
        ensure!(
            request.is_object() && serde_json::to_vec(&request)?.len() <= 256 * 1024 - 256,
            "Invalid or oversized remote automation request"
        );
        self.automation = Some(Automation {
            request: Some(request),
            reply,
        });
        Ok(())
    }

    pub(super) fn cancel_automation(&mut self) {
        self.finish(json!({"error":"Remote automation cancelled"}));
        // Revoking the last hidden grant also stops background ticks.
        let _ = self.requests.send(Local::Request(
            json!({"op":"poll","width":2,"height":2,"hidden":true,"automation":"cancel"}),
        ));
    }

    fn finish(&mut self, result: Value) {
        if let Some(pending) = self.automation.take() {
            let _ = pending.reply.send(result);
        }
    }

    pub(super) fn background(&mut self) -> Result<Option<(String, String)>> {
        if self.automation.is_none() {
            return Ok(None);
        }
        Ok(self
            .poll(None)?
            .filter(|update| !update.certificate_error)
            .map(|update| (update.url, update.title)))
    }

    fn poll(&mut self, size: Option<(u32, u32)>) -> Result<Option<Update>> {
        let result = self.exchange(size);
        if let Err(error) = &result {
            self.finish(json!({"error":format!("Remote browser disconnected: {error}")}));
        }
        result
    }

    fn exchange(&mut self, size: Option<(u32, u32)>) -> Result<Option<Update>> {
        let mut update = match self.replies.try_recv() {
            Ok(reply) => reply?,
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(anyhow!("Workspace tunnel stopped"));
            }
        };
        self.origin_epoch = update.origin_epoch;
        if self
            .automation
            .as_ref()
            .is_some_and(|pending| pending.request.is_none())
            && update.automation != "pending"
        {
            self.finish(if update.automation.is_object() {
                update.automation.take()
            } else {
                json!({"error":"Local browser worker did not acknowledge automation"})
            });
        }
        let (width, height) = size.unwrap_or((update.width, update.height));
        let mut poll = json!({"op":"poll","width":width,"height":height,"hidden":size.is_none()});
        let navigating = self.events.iter().any(|e| e["type"] == "navigate");
        if let Some(pending) = &mut self.automation {
            poll["automation"] = pending.request.take().unwrap_or_else(|| json!("poll"));
        } else if size.is_some() {
            // The worker accepts at most 256 events per request.
            poll["events"] =
                Value::Array(self.events.drain(..self.events.len().min(256)).collect());
        }
        self.requests
            .send(Local::Request(poll))
            .map_err(|_| anyhow!("Workspace tunnel stopped"))?;
        Ok((!navigating).then_some(update))
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.requests.send(Local::Stop);
        self.finish(json!({"error":"Remote browser closed"}));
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
            Some(viewer) => viewer.poll(Some((width, height))),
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
                self.revoke_agent(&self.tabs.selected.clone());
                self.status = Default::default();
                if let Some(image) = self.surface.borrow_mut().image.take() {
                    let _ = window.drop_image(image);
                }
                self.error = Some(format!(
                    "Remote browser disconnected: {error:#}. Reload to retry."
                ));
                self.refresh_chrome(cx);
                self.page_view.update(cx, |_, cx| cx.notify());
                cx.notify();
                return;
            }
        };
        let navigated = !update.certificate_error && update.url != self.url;
        let certificate_changed = self.status.certificate_error != update.certificate_error;
        let changed = navigated
            || self.status.loading != update.loading
            || self.status.title != update.title
            || self.status.error != update.page_error
            || certificate_changed
            || self.status.can_back != update.can_back
            || self.status.can_forward != update.can_forward;
        self.status.loading = update.loading;
        self.status.can_back = update.can_back;
        self.status.can_forward = update.can_forward;
        self.status.error = update.page_error;
        self.status.certificate_error = update.certificate_error;
        self.status.title = update.title;
        if certificate_changed {
            self.page_view.update(cx, |_, cx| cx.notify());
        }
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
        if self.status.certificate_error {
            return;
        }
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
        if self.status.certificate_error {
            return;
        }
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

    fn test_viewer() -> (Viewer, mpsc::Receiver<Local>, mpsc::Sender<Result<Update>>) {
        let (requests, polls) = mpsc::channel();
        let (send, replies) = mpsc::channel();
        let viewer = Viewer {
            origin_epoch: 1,
            requests: Arc::new(requests),
            replies,
            events: vec![],
            automation: None,
        };
        (viewer, polls, send)
    }

    fn request(polls: &mpsc::Receiver<Local>) -> Result<Value> {
        let Local::Request(value) = polls.try_recv()? else {
            anyhow::bail!("expected page request")
        };
        Ok(value)
    }

    #[test]
    fn hidden_viewer_suspends_paints_and_drop_ends_the_tunnel() {
        let (viewer, polls, _) = test_viewer();
        viewer.hide();
        assert!(matches!(polls.try_recv(), Ok(Local::Hide)));
        drop(viewer);
        assert!(matches!(polls.try_recv(), Ok(Local::Stop)));
    }

    #[test]
    fn local_frames_are_bounded_and_never_video() -> Result<()> {
        let mut reply =
            json!({"title":"page","url":"http://localhost/", "width":2, "height":2, "pixels":16});
        let mut bytes = &[4; 16][..];
        let page = Update::decode(reply.clone(), &mut bytes, "peer")?;
        assert_eq!(page.pixels, Some(vec![4; 16]));
        assert!(Update::decode(reply.clone(), &mut bytes, "peer").is_err());
        reply["pixels"] = 17.into();
        assert!(Update::decode(reply.clone(), &mut &[4; 17][..], "peer").is_err());
        reply["pixels"] = 0.into();
        reply["h264"] = "legacy".into();
        assert!(Update::decode(reply, &mut bytes, "peer").is_err());
        Ok(())
    }

    #[test]
    fn tls_error_names_routed_machine_and_local_validation() -> Result<()> {
        let mut reply = json!({
            "title":"", "url":"https://localhost/", "width":800, "height":600,
            "page_error":"HTTPS blocked"
        });
        let old = Update::decode(reply.clone(), &mut std::io::empty(), "dev-worker")?;
        assert_eq!(old.page_error.as_deref(), Some("HTTPS blocked"));
        reply["certificate_error"] = json!(true);
        let new = Update::decode(reply, &mut std::io::empty(), "dev-worker")?;
        assert_eq!(
            new.page_error.as_deref(),
            Some("Via dev-worker (TLS checked locally): HTTPS blocked")
        );
        Ok(())
    }

    #[test]
    fn hidden_automation_ignores_cancelled_replies() -> Result<()> {
        let (mut viewer, polls, send) = test_viewer();
        let update = |result: Value| {
            let update = serde_json::from_value(json!({
                "title":"Page","url":"https://example.org","width":800,"height":600,
                "automation":result
            }))
            .unwrap();
            send.send(Ok(update)).unwrap();
        };

        update(Value::Null);
        assert!(viewer.background()?.is_none());
        assert!(polls.try_recv().is_err());

        let (reply, results) = mpsc::channel();
        let command = json!({"op":"snapshot","origin":"https://example.org"});
        viewer.automate(command.clone(), reply.clone())?;
        assert!(viewer.automate(command.clone(), reply.clone()).is_err());
        assert_eq!(
            viewer.background()?,
            Some(("https://example.org".into(), "Page".into()))
        );
        let start = request(&polls)?;
        assert_eq!(start["hidden"], true);
        assert_eq!(start["automation"], command);

        update(json!("pending"));
        viewer.background()?;
        let poll = request(&polls)?;
        assert_eq!(poll["automation"], "poll");

        viewer.cancel_automation();
        assert_eq!(request(&polls)?["automation"], "cancel");
        assert!(results.try_recv()?["error"].is_string());
        viewer.automate(command.clone(), reply.clone())?;
        update(json!({"stale":true}));
        viewer.background()?;
        let replacement = request(&polls)?;
        assert_eq!(replacement["automation"], command);
        assert!(results.try_recv().is_err());

        update(json!({"done":true}));
        viewer.background()?;
        assert_eq!(results.try_recv()?, json!({"done":true}));

        viewer.automate(command, reply)?;
        drop(send);
        assert!(viewer.background().is_err());
        assert!(results.try_recv()?["error"].is_string());
        Ok(())
    }

    #[test]
    fn unsupported_worker_and_drop_fail_closed() -> Result<()> {
        let (mut viewer, polls, send) = test_viewer();
        let (reply, results) = mpsc::channel();
        let command = json!({"op":"snapshot","origin":"https://example.org"});
        assert!(
            viewer
                .automate(
                    json!({"op":"eval","expression":"x".repeat(256 * 1024)}),
                    reply.clone()
                )
                .is_err()
        );
        viewer.automate(command.clone(), reply.clone())?;
        for _ in 0..2 {
            send.send(Ok(serde_json::from_value(json!({
                "title":"Page","url":"https://example.org","width":800,"height":600
            }))?))
            .unwrap();
            viewer.poll(Some((800, 600)))?;
        }
        assert_eq!(request(&polls)?["automation"], command);
        assert!(request(&polls)?.get("automation").is_none());
        assert!(results.try_recv()?["error"].is_string());

        viewer.automate(command, reply)?;
        drop(viewer);
        assert!(results.try_recv()?["error"].is_string());
        Ok(())
    }

    #[gpui::test]
    fn tabs_open_only_when_visible_and_close_independently(cx: &mut gpui::TestAppContext) {
        use gpui::{px, size};
        cx.update(herdr_shell::init);
        let runtime = herdr_shell::ShellRuntime::new_isolated_with_components(
            crate::browser_chrome::components(),
        )
        .unwrap();
        let (send, calls) = mpsc::channel();
        let mut core = crate::hc::with_test_rpc(move |rpc| {
            send.send(rpc["params"].clone()).unwrap();
            // A legacy peer must not cause a browser launch or receive page metadata.
            Some(Ok(json!({"title":"Page","width":1920,"height":1080})))
        });
        Arc::get_mut(&mut core).unwrap().hello = json!({"features":["browser_tcp_v1"]});
        let options = BrowserOptions {
            workspace: "remote".into(),
            pane: "viewer".into(),
            url: "https://first.test".into(),
            tabs: Default::default(),
            profile_root: Default::default(),
            remote: true,
            remote_core: Some(core),
            remote_machine: Some(crate::mirror_sync::BrowserDestination {
                id: "peer".into(),
                ssh: false,
            }),
        };
        let (view, cx) =
            cx.add_window_view(|window, cx| BrowserPane::new(options, runtime, window, cx));
        view.update_in(cx, |pane, window, cx| {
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
                let open = calls.recv().unwrap();
                assert_eq!(open["on"], "peer");
                assert_eq!(open["request"], json!({"op":"open","protocol":"tcp-v1"}));
                assert!(pane.browser.is_none());
                sessions.push(open["session"].clone());
                let close = calls.recv().unwrap();
                assert_eq!(close["request"]["op"], "close");
                assert_eq!(close["session"], open["session"]);
            }
            assert_ne!(sessions[0], sessions[1]);
            pane.close(window, cx);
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
            machine: crate::mirror_sync::BrowserDestination {
                id: "machine-id".into(),
                ssh: true,
            },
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
            assert_eq!(params["transport"], "ssh");
            assert_eq!(params["request"]["op"], "open");
            assert_eq!(
                params["request"],
                json!({"op":"open","protocol":"tcp-v1","listeners":true})
            );
            assert_eq!(close["params"]["session"], session);
            assert_eq!(close["params"]["request"]["op"], "close");
        }
    }
}
