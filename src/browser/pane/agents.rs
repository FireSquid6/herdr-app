//! Native-only approval and action dispatch. Tokens never enter the mod tree,
//! renderer, layout document, audit trail, or remote worker.
mod controls;
#[cfg(test)]
mod tests;
mod upload;
use super::*;
use crate::browser::{automation::Engine, web_origin};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::VecDeque, io::Read, sync::mpsc, time::Instant};

type Reply = mpsc::Sender<Value>;

fn token() -> Result<String> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Grant {
    token: String,
    name: String,
    control: bool,
    eval: bool,
    sensitive: bool,
    upload: bool,
}

impl Grant {
    fn parse(request: &Value) -> Result<Self> {
        let name = request["agent"].as_str().context("Provide an agent name")?;
        ensure!(
            !name.is_empty()
                && name.len() <= 40
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "Invalid agent name"
        );
        let control = match request["mode"].as_str() {
            Some("control") => true,
            Some("observe") => false,
            _ => bail!("Expected observe or control"),
        };
        let grant = Self {
            token: token()?,
            name: name.into(),
            control,
            eval: request["eval"] == true,
            sensitive: request["sensitive"] == true,
            upload: request["upload"] == true,
        };
        ensure!(
            control || !(grant.eval || grant.upload),
            "Observers cannot execute scripts or upload files"
        );
        Ok(grant)
    }

    fn label(&self) -> String {
        let mut scopes = vec![if self.control { "control" } else { "observe" }];
        if self.eval {
            scopes.push("run arbitrary JS");
        }
        if self.sensitive {
            scopes.push("read response bodies");
        }
        if self.upload {
            scopes.push("request uploads");
        }
        format!("{} · {}", self.name, scopes.join(", "))
    }

    fn check(&self, request: &Value) -> Result<()> {
        match request["op"].as_str().unwrap_or_default() {
            "history" | "detach" | "console" | "network" | "visible" | "text" | "inspect"
            | "styles" | "html" | "bounds" => (),
            "snapshot" | "screenshot" => ensure!(
                self.control || request["annotate"] != true,
                "Annotations require control"
            ),
            "response" => ensure!(self.sensitive, "Response access not granted"),
            "eval" => ensure!(self.eval, "Script execution not granted"),
            "upload" => ensure!(self.upload, "Uploads not granted"),
            "click" | "dblclick" | "hover" | "fill" | "type" | "press" | "select" | "check"
            | "scroll" | "drag" | "focus" | "highlight" | "navigate" | "back" | "forward"
            | "reload" | "stop" | "theme" | "viewport" | "tab.new" | "close" | "mock"
            | "unmock" => ensure!(self.control, "This grant is read-only"),
            _ => bail!("Unknown browser operation"),
        }
        Ok(())
    }
}

struct Prompt {
    created: Instant,
    label: String,
    reply: Reply,
    action: Approval,
}

enum Approval {
    Attach(Grant),
    Once(Value, Option<upload::Selection>),
}

struct Pending {
    reply: Reply,
    remote: Option<mpsc::Receiver<Value>>,
    started: Instant,
}

#[derive(Default)]
pub(super) struct Session {
    origin: String,
    epoch: u64,
    uploads: Vec<upload::Snapshot>,
    grants: Vec<Grant>,
    prompt: Option<Prompt>,
    engine: Option<Engine>,
    pending: Option<Pending>,
    paused: bool,
    show_history: bool,
    history: VecDeque<String>,
}

fn fail(reply: Reply, message: &str) {
    let _ = reply.send(json!({"error":message}));
}

impl Session {
    fn record(&mut self, message: String) {
        if self.history.len() == 100 {
            self.history.pop_front();
        }
        self.history.push_back(message);
    }

    fn cancel(&mut self) {
        if let Some(prompt) = self.prompt.take() {
            fail(prompt.reply, "Approval dismissed");
        }
        if let Some(pending) = self.pending.take() {
            fail(pending.reply, "Browser operation cancelled");
        }
        if let Some(mut engine) = self.engine.take() {
            engine.cancel();
        }
    }

    fn authorize(&self, request: &Value, origin: &str) -> Result<&Grant> {
        ensure!(origin == self.origin, "Origin changed; attach again");
        let grant = self
            .grants
            .iter()
            .find(|grant| request["token"] == grant.token)
            .context("Invalid or revoked tab grant")?;
        ensure!(
            !self.paused || matches!(request["op"].as_str(), Some("detach" | "history")),
            "Paused by user"
        );
        grant.check(request)?;
        if matches!(request["op"].as_str(), Some("navigate" | "tab.new"))
            && let Some(url) = request["url"].as_str()
        {
            ensure!(
                web_origin(url)? == origin,
                "Navigation outside approved origin"
            );
        }
        Ok(grant)
    }

    fn poll(&mut self) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if pending.started.elapsed() > Duration::from_secs(20) {
            return true;
        }
        let result = if let Some(rx) = &pending.remote {
            match rx.try_recv() {
                Ok(value) => Some(value),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(json!({"error":"Remote browser disconnected"})),
            }
        } else {
            self.engine
                .as_mut()
                .and_then(Engine::poll)
                .map(|result| result.unwrap_or_else(|e| json!({"error":e.to_string()})))
        };
        if let Some(result) = result {
            let _ = self.pending.take().unwrap().reply.send(result);
        }
        false
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl BrowserPane {
    pub(crate) fn agent_tabs(&self) -> Vec<Value> {
        let profile = if self.options.remote || self.options.tabs.ephemeral {
            "ephemeral"
        } else {
            "workspace"
        };
        self.tabs.items.iter().map(|tab| {
            let selected = tab.id == self.tabs.selected;
            json!({
                "pane": self.options.pane, "tab": tab.id, "selected": selected,
                "visible": selected && self.visible, "origin": web_origin(&tab.url).ok(),
                "remote": self.options.remote, "profile": profile,
                "attached": self.agents.get(&tab.id).is_some_and(|session| !session.grants.is_empty()),
            })
        }).collect()
    }

    fn origin_epoch(&self, tab: &str) -> Result<u64> {
        let (viewer, shared) = if tab == self.tabs.selected {
            (&self.viewer, &self.shared)
        } else {
            let page = self.inactive.get(tab).context("Tab closed")?;
            (&page.viewer, &page.shared)
        };
        let epoch = if self.options.remote {
            viewer
                .as_ref()
                .context("Remote browser unavailable")?
                .origin_epoch
        } else {
            let status = shared.status.lock().unwrap();
            ensure!(!status.certificate_error, "Page certificate validation failed");
            status.origin_epoch
        };
        ensure!(epoch != 0, "Page not ready or worker requires update");
        Ok(epoch)
    }

    fn page_origin(&self, tab: &str) -> Result<String> {
        ensure!(
            !self.closed && self.tabs.items.iter().any(|t| t.id == tab),
            "Unknown browser tab"
        );
        let (browser, viewer, url) = if tab == self.tabs.selected {
            (&self.browser, &self.viewer, &self.url)
        } else {
            let page = self.inactive.get(tab).context("Tab not loaded")?;
            (&page.browser, &page.viewer, &page.url)
        };
        let origin = web_origin(url)?;
        let epoch = self.origin_epoch(tab)?;
        ensure!(
            self.agents.get(tab).is_none_or(|s| s.epoch == epoch),
            "Page changed origin; attach again"
        );
        if self.options.remote {
            ensure!(viewer.is_some(), "Remote browser offline");
        } else {
            let frame = browser
                .as_ref()
                .filter(|b| b.is_valid() != 0)
                .and_then(|b| b.main_frame())
                .context("Page not ready")?;
            let url = cef::CefString::from(&frame.url()).to_string();
            ensure!(web_origin(&url)? == origin, "Page origin changing");
        }
        Ok(origin)
    }

    pub(crate) fn agent_authorize(&self, request: &Value) -> Result<()> {
        let tab = request["tab"].as_str().context("Missing tab")?;
        let session = self.agents.get(tab).context("Attach to this tab first")?;
        let grant = session.authorize(request, &self.page_origin(tab)?)?;
        ensure!(
            session.pending.is_none() && session.prompt.is_none(),
            "Tab busy"
        );
        ensure!(grant.control, "Control required");
        Ok(())
    }

    fn cancel_remote_agent(&mut self, tab: &str) {
        let viewer = if tab == self.tabs.selected {
            self.viewer.as_mut()
        } else {
            self.inactive
                .get_mut(tab)
                .and_then(|page| page.viewer.as_mut())
        };
        if let Some(viewer) = viewer {
            viewer.cancel_automation();
        }
    }

    pub(super) fn revoke_agent(&mut self, tab: &str) {
        if self.agents.remove(tab).is_some() {
            self.cancel_remote_agent(tab);
        }
    }

    pub(crate) fn revoke_all(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agents.is_empty() {
            return false;
        }
        for tab in self.agents.keys().cloned().collect::<Vec<_>>() {
            self.revoke_agent(&tab);
        }
        cx.notify();
        true
    }

    pub(super) fn agent_active(&self) -> bool {
        self.agents
            .get(&self.tabs.selected)
            .is_some_and(|session| !session.paused)
    }

    pub(super) fn user_takeover(&mut self, cx: &mut Context<Self>) {
        if self.agents.is_empty() {
            return;
        }
        let tab = self.tabs.selected.clone();
        if let Some(session) = self.agents.get_mut(&tab)
            && !session.paused
        {
            session.cancel();
            session.paused = true;
            session.record("Human takeover".into());
            if session.grants.is_empty() {
                self.agents.remove(&tab);
            }
            self.cancel_remote_agent(&tab);
            cx.notify();
        }
    }

    fn background_agent(&mut self, tab: &str, cx: &mut Context<Self>) -> Result<()> {
        let (viewer, url, status) = if tab == self.tabs.selected {
            (&mut self.viewer, &mut self.url, &mut self.status)
        } else {
            let page = self.inactive.get_mut(tab).context("Tab closed")?;
            (&mut page.viewer, &mut page.url, &mut page.status)
        };
        let viewer = viewer.as_mut().context("Remote browser disconnected")?;
        let Some((next, title)) = viewer.background()? else {
            return Ok(());
        };
        status.title = title;
        if *url != next {
            let item = self
                .tabs
                .items
                .iter_mut()
                .find(|item| item.id == tab)
                .context("Tab closed")?;
            item.url = next.clone();
            *url = next.clone();
            cx.emit(BrowserEvent::Navigated {
                tab: tab.into(),
                url: next,
            });
        }
        Ok(())
    }

    pub(super) fn agent_tick(&mut self, cx: &mut Context<Self>) {
        if self.agents.is_empty() {
            return;
        }
        for tab in self.agents.keys().cloned().collect::<Vec<_>>() {
            let hidden_remote = self.options.remote && (tab != self.tabs.selected || !self.visible);
            if (hidden_remote && self.background_agent(&tab, cx).is_err())
                || self.origin_epoch(&tab).ok() != Some(self.agents[&tab].epoch)
            {
                self.revoke_agent(&tab);
                cx.notify();
                continue;
            }
            let session = self.agents.get_mut(&tab).unwrap();
            if session
                .prompt
                .as_ref()
                .is_some_and(|p| p.created.elapsed() >= Duration::from_secs(60))
            {
                fail(session.prompt.take().unwrap().reply, "Approval expired");
                cx.notify();
            }
            if (session.prompt.is_none() && session.grants.is_empty()) || session.poll() {
                self.revoke_agent(&tab);
                cx.notify();
            }
        }
    }

    pub(crate) fn agent_request(
        &mut self,
        mut request: Value,
        reply: Reply,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let tab = request["tab"].as_str().context("Missing tab")?.to_owned();
        let origin = self.page_origin(&tab)?;
        let op = request["op"]
            .as_str()
            .context("Missing operation")?
            .to_owned();
        if op == "attach" {
            ensure!(
                self.visible && tab == self.tabs.selected,
                "Show this tab to approve attachment"
            );
            let grant = Grant::parse(&request)?;
            ensure!(
                !grant.upload || !self.options.remote,
                "Remote upload unavailable"
            );
            let epoch = self.origin_epoch(&tab)?;
            let session = self.agents.entry(tab).or_default();
            session.epoch = epoch;
            ensure!(
                session.origin.is_empty() || session.origin == origin,
                "Origin changing"
            );
            ensure!(
                !session.paused && session.prompt.is_none() && session.pending.is_none(),
                "Tab busy or paused"
            );
            ensure!(
                session.grants.len() < 8
                    && !session
                        .grants
                        .iter()
                        .any(|g| g.name == grant.name || (grant.control && g.control)),
                "Agent name or control lease already in use"
            );
            session.origin = origin;
            session.prompt = Some(Prompt {
                created: Instant::now(),
                label: format!("Allow {}?", grant.label()),
                reply,
                action: Approval::Attach(grant),
            });
            cx.notify();
            return Ok(());
        }
        let session = self
            .agents
            .get_mut(&tab)
            .context("Attach to this tab first")?;
        let grant = session.authorize(&request, &origin)?;
        let name = grant.name.clone();
        if op == "detach" {
            let control = grant.control;
            ensure!(
                session.pending.is_none() && session.prompt.is_none(),
                "Tab busy"
            );
            session.grants.retain(|g| g.name != name);
            session.record(format!("Detached {name}"));
            if session.grants.is_empty() {
                self.revoke_agent(&tab);
            } else if control {
                session.cancel();
                session.uploads.clear();
                self.cancel_remote_agent(&tab);
            }
            let _ = reply.send(json!({"detached":true}));
            cx.notify();
            return Ok(());
        }
        if op == "history" {
            let _ = reply.send(json!({"entries":session.history}));
            return Ok(());
        }
        ensure!(
            session.pending.is_none() && session.prompt.is_none(),
            "Tab busy"
        );
        let host = gpui::http_client::Url::parse(&origin)?;
        let local = matches!(host.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let confirm = !local
            && matches!(
                op.as_str(),
                "click"
                    | "dblclick"
                    | "press"
                    | "check"
                    | "select"
                    | "drag"
                    | "fill"
                    | "type"
                    | "eval"
                    | "mock"
                    | "navigate"
            );
        if confirm || op == "upload" {
            ensure!(
                self.visible && tab == self.tabs.selected,
                "Show this tab to approve this operation"
            );
            let mut label = format!("{name}: allow {op} once?");
            if let Some(reference) = request["ref"].as_str() {
                ensure!(
                    reference.len() == 32 && reference.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Invalid reference"
                );
                label.push_str(&format!(" Element {reference}"));
            } else if let (Some(x), Some(y)) = (request["x"].as_i64(), request["y"].as_i64()) {
                label.push_str(&format!(" At ({x}, {y})"));
            }
            let selection = if op == "upload" {
                ensure!(
                    session.uploads.len() < 8,
                    "Upload limit reached; detach to release files"
                );
                let path = request["path"].as_str().context("Missing file path")?;
                label.push_str(&format!(" {path:?}"));
                Some(upload::Selection::open(path)?)
            } else {
                None
            };
            session.prompt = Some(Prompt {
                created: Instant::now(),
                label,
                reply,
                action: Approval::Once(request, selection),
            });
            cx.notify();
            return Ok(());
        }
        self.dispatch_agent(&tab, &mut request, reply, cx)
    }

    fn dispatch_agent(
        &mut self,
        tab: &str,
        request: &mut Value,
        reply: Reply,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let origin = self.page_origin(tab)?;
        let session = self.agents.get_mut(tab).context("Grant expired")?;
        let grant = session.authorize(request, &origin)?;
        let op = request["op"]
            .as_str()
            .context("Missing operation")?
            .to_owned();
        session.record(format!("{}: {op}", grant.name));
        cx.notify();
        let fields = request
            .as_object_mut()
            .context("Expected browser command")?;
        for key in ["token", "pane", "tab", "agent"] {
            fields.remove(key);
        }
        request["origin"] = json!(origin);
        request["origin_epoch"] = json!(session.epoch);
        let (browser, viewer) = if tab == self.tabs.selected {
            self.shared.abandon_file_prompt();
            (&self.browser, &mut self.viewer)
        } else {
            let page = self.inactive.get_mut(tab).context("Tab closed")?;
            page.shared.abandon_file_prompt();
            (&page.browser, &mut page.viewer)
        };
        let mut pending = Pending {
            reply,
            remote: None,
            started: Instant::now(),
        };
        if self.options.remote {
            let (tx, rx) = mpsc::channel();
            viewer
                .as_mut()
                .context("Remote browser disconnected")?
                .automate(request.take(), tx)?;
            pending.remote = Some(rx);
            session.pending = Some(pending);
            return Ok(());
        }
        let browser = browser.as_ref().context("No live browser")?;
        match op.as_str() {
            "navigate" => browser
                .main_frame()
                .context("Missing main frame")?
                .load_url(Some(
                    &request["url"].as_str().context("Missing URL")?.into(),
                )),
            "back" => browser.go_back(),
            "forward" => browser.go_forward(),
            "stop" => browser.stop_load(),
            "reload" => browser.reload(),
            _ => {
                let engine = match &mut session.engine {
                    Some(engine) => engine,
                    None => session.engine.insert(Engine::new(
                        browser.host().context("Missing browser host")?,
                    )?),
                };
                engine.start(request.take())?;
                session.pending = Some(pending);
                return Ok(());
            }
        }
        let _ = pending.reply.send(json!({"dispatched":true}));
        Ok(())
    }
}
