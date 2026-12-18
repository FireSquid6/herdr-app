mod render;
use super::*;
use crate::desktop::{self, Attachment, Desktop, Record, Route};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{Bounds, KeyDownEvent, KeyUpEvent, MouseButton, RenderImage, canvas, point, px, size};
use std::{cell::Cell, rc::Rc, sync::mpsc::Sender, time::Instant};

#[derive(Default)]
pub(super) struct Desktops {
    records: BTreeMap<String, Record>,
    opened: bool,
    slots: HashMap<String, Slot>,
}

struct Grant {
    secret: String,
    control: bool,
    creator: bool,
}

struct Approval {
    who: String,
    control: bool,
    expires: Instant,
    reply: Sender<Value>,
}

#[derive(Clone, Copy, PartialEq)]
enum Confirm {
    Close,
    Restart,
}

struct Slot {
    desktop: Desktop,
    focus: FocusHandle,
    instance: String,
    state: Value,
    attached: bool,
    image: Option<(u16, u16, Arc<RenderImage>)>,
    surface: Rc<Cell<Bounds<Pixels>>>,
    taking: bool,
    modifiers: Modifiers,
    grant: Option<Grant>,
    approval: Option<Approval>,
    confirm: Option<Confirm>,
    opening: Option<(String, Sender<Value>)>,
    tasks: Vec<Task<()>>,
    _blur: Subscription,
    _activation: Subscription,
}

impl Slot {
    fn can_take(&self) -> bool {
        self.image.is_some() && if self.attached {
            desktop::attachment_control(&self.state)
        } else {
            self.state["capabilities"]["heldInput"] == true
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.attached {
            self.desktop.release();
        }
        if let Some(approval) = self.approval.take() {
            let _ = approval.reply.send(json!({"error":"Desktop approval cancelled"}));
        }
        if let Some((_, reply)) = self.opening.take() {
            let _ = reply.send(json!({"error":"Desktop open interrupted; inspect its pane"}));
        }
    }
}

fn desktop_node(node: &Node) -> bool {
    matches!(node.content(), Some(Content::Desktop { desktop: true }))
}

fn owner<'a>(model: &'a Model, pane: &str) -> Option<&'a crate::model::Space> {
    let mut matches = model.spaces.iter().flat_map(|space| {
        space.tabs.iter().flat_map(move |tab| {
            tab.root
                .walk()
                .into_iter()
                .filter_map(move |node| (node.id == pane).then_some((space, node)))
        })
    });
    let (space, node) = matches.next()?;
    (desktop_node(node) && matches.next().is_none()).then_some(space)
}

fn read_only(action: &str) -> bool {
    matches!(
        action,
        "info"
            | "screenshot"
            | "window.list"
            | "window.events"
            | "window.wait"
            | "clipboard.read"
            | "ax.snapshot"
            | "ax.inspect"
    )
}

fn allowed(action: &str) -> bool {
    read_only(action)
        || matches!(
            action,
            "close"
                | "exec"
                | "resize"
                | "clipboard.write"
                | "clipboard.clear"
                | "input.move"
                | "input.click"
                | "input.button"
                | "input.drag"
                | "input.scroll"
                | "input.key"
                | "input.keyState"
                | "input.type"
                | "input.release"
                | "window.focus"
                | "window.maximize"
                | "window.minimize"
                | "window.fullscreen"
                | "window.close"
                | "window.move"
                | "window.resize"
                | "ax.click"
                | "ax.fill"
        )
}

impl AppWindow {
    pub(super) fn desktop_records(&mut self) -> Result<()> {
        if !self.desktops.opened {
            self.desktops.records =
                desktop::records().context("Cannot read desktop ownership; no sessions were touched")?;
            self.desktops.opened = true;
        }
        Ok(())
    }

    fn desktop_route(&self, record: &Record) -> Result<Route> {
        if let Some(attachment) = &record.attachment {
            ensure!(record.machine.is_none(), "External ADM sessions are local only");
            return Ok(Route::Attached(attachment.clone()));
        }
        let Some(machine) = record.machine.as_deref() else {
            return Ok(Route::Local(desktop::local_namespace()?));
        };
        let peer = self
            .documents
            .get(machine)
            .filter(|slot| slot.connected)
            .and_then(|slot| slot.network_peer.as_ref());
        ensure!(
            peer.is_some() && peer == record.peer.as_ref(),
            "Desktop requires its original paired machine; no local fallback"
        );
        Ok(Route::Remote {
            core: self.core.clone(),
            peer: peer.unwrap().clone(),
        })
    }

    pub(super) fn desktop_focus(&self, pane: &str) -> Option<FocusHandle> {
        self.desktops.slots.get(pane).map(|slot| slot.focus.clone())
    }

    fn stop_desktop(&mut self, pane: &str, window: &mut Window) {
        if let Some(mut slot) = self.desktops.slots.remove(pane) {
            slot.desktop.release();
            if let Some((_, _, image)) = slot.image.take() {
                let _ = window.drop_image(image);
            }
        }
    }

    pub(super) fn sync_desktops(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible: HashSet<_> = if self
            .shown_chrome()
            .visible_blocks()
            .iter()
            .any(|node| matches!(node.content(), Some(Content::Context { .. })))
        {
            self.model
                .active_tab()
                .into_iter()
                .flat_map(|tab| tab.shown().visible_blocks())
                .filter(|node| desktop_node(node))
                .map(|node| node.id.clone())
                .collect()
        } else {
            HashSet::new()
        };
        if visible.is_empty() && self.desktops.slots.is_empty() {
            return;
        }
        if let Err(error) = self.desktop_records() {
            tracing::warn!(%error);
            return;
        }
        let gone: Vec<_> = self
            .desktops
            .slots
            .keys()
            .filter(|pane| {
                let Some(record) = self.desktops.records.get(*pane) else {
                    return true;
                };
                self.desktop_route(record).is_err()
                    || owner(&self.model, pane).is_none_or(|space| space.machine != record.machine)
            })
            .cloned()
            .collect();
        for pane in gone {
            self.stop_desktop(&pane, window);
        }
        let modal = self.overlays.iter().any(|overlay| overlay.kind.modal_keys());
        for (pane, slot) in &mut self.desktops.slots {
            let shown = visible.contains(pane);
            slot.desktop.set_visible(shown);
            if !shown && let Some((_, _, image)) = slot.image.take() {
                let _ = window.drop_image(image);
            }
            if slot.taking && (!shown || modal || !window.is_window_active() || !slot.focus.is_focused(window)) {
                slot.taking = false;
                slot.desktop.release();
                cx.notify();
            }
        }
        for pane in visible {
            if !self.desktops.slots.contains_key(&pane)
                && let Some(record) = self.desktops.records.get(&pane)
                && owner(&self.model, &pane).is_some_and(|space| space.machine == record.machine)
                && self.start_desktop(&pane, false, None, window, cx).is_ok()
            {
                self.desktops.slots[&pane].desktop.set_visible(true);
            }
        }
    }

    fn start_desktop(
        &mut self,
        pane: &str,
        create: bool,
        opening: Option<(String, Sender<Value>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let record = self
            .desktops
            .records
            .get(pane)
            .context("Desktop has no private ownership record on this app")?
            .clone();
        let route = self.desktop_route(&record)?;
        let focus = cx.focus_handle();
        let instance = desktop::secret()?;
        let attached = record.attachment.is_some();
        ensure!(!attached || opening.is_none(), "External sessions cannot receive desktop grants");
        let desktop = Desktop::start(route, record, create)?;
        let state = desktop.state.clone();
        let frames = desktop.frames.clone();
        let mut tasks = Vec::new();
        {
            let (pane, instance) = (pane.to_owned(), instance.clone());
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(update) = state.recv().await {
                    if this
                        .update_in(cx, |this, window, cx| {
                            this.desktop_state(&pane, &instance, update, window, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        {
            let (pane, instance) = (pane.to_owned(), instance.clone());
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(frame) = frames.recv().await {
                    if this
                        .update_in(cx, |this, window, cx| {
                            let Some(slot) = this
                                .desktops
                                .slots
                                .get_mut(&pane)
                                .filter(|slot| slot.instance == instance)
                            else {
                                return;
                            };
                            if slot.attached && slot.state.get("error").is_some() {
                                return;
                            }
                            if !this
                                .model
                                .active_tab()
                                .is_some_and(|tab| tab.shown().visible_blocks().iter().any(|node| node.id == pane))
                            {
                                return;
                            }
                            let (width, height) = (frame.width, frame.height);
                            let Some(buffer) = image::RgbaImage::from_raw(width.into(), height.into(), frame.pixels)
                            else {
                                return;
                            };
                            let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)]));
                            if let Some((_, _, old)) = slot.image.replace((width, height, image)) {
                                let _ = window.drop_image(old);
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        let id = pane.to_owned();
        let blur = cx.on_blur(&focus, window, move |this, _, cx| this.release_desktop(&id, false, cx));
        let activation = cx.observe_window_activation(window, |this, window, cx| this.sync_desktops(window, cx));
        self.desktops.slots.insert(
            pane.into(),
            Slot {
                desktop,
                focus,
                instance,
                state: json!({"status":"connecting"}),
                attached,
                image: None,
                surface: Rc::new(Cell::new(Bounds::default())),
                taking: false,
                modifiers: Modifiers::default(),
                grant: None,
                approval: None,
                confirm: None,
                opening,
                tasks,
                _blur: blur,
                _activation: activation,
            },
        );
        Ok(())
    }

    fn desktop_state(
        &mut self,
        pane: &str,
        instance: &str,
        update: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self
            .desktops
            .slots
            .get_mut(pane)
            .filter(|slot| slot.instance == instance)
        else {
            return;
        };
        if let Some(error) = update["input_error"].as_str() {
            slot.taking = false;
            slot.desktop.release();
            slot.state["input_error"] = json!(error);
            cx.notify();
            return;
        }
        if let Some((secret, reply)) = slot.opening.take() {
            let result = if update["status"] == "running" {
                slot.grant = Some(Grant {
                    secret: secret.clone(),
                    control: true,
                    creator: true,
                });
                json!({"pane":pane,"token":secret,"status":update["status"],"width":update["width"],"height":update["height"]})
            } else {
                json!({"pane":pane,"error":update["error"].as_str().unwrap_or("Desktop could not start; inspect the pane")})
            };
            let _ = reply.send(result);
        }
        if update.get("error").is_some() || update["status"] == "unavailable" {
            slot.taking = false;
            slot.desktop.release();
            if let Some((_, _, image)) = slot.image.take() {
                let _ = window.drop_image(image);
            }
        }
        slot.state = update;
        cx.notify();
    }

    fn place_desktop(
        &mut self,
        args: &Value,
        recover: Option<&str>,
        attachment: Option<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(String, Record)> {
        self.desktop_records()?;
        let place = Self::arg(args, "place").unwrap_or("tab");
        ensure!(
            matches!(place, "tab" | "right" | "down"),
            "Desktop place is tab, right or down"
        );
        let target = Self::owned(args, "pane").or_else(|| self.model.focused_pane());
        let space = if place == "tab" {
            Self::owned(args, "space").or_else(|| self.model.active.clone())
        } else {
            ensure!(
                Self::arg(args, "space").is_none(),
                "Use --pane for a split, not --space"
            );
            target
                .as_deref()
                .and_then(|pane| self.model.space_of(pane))
                .map(|space| space.id.clone())
        }
        .context("Open a space before placing a desktop")?;
        ensure!(
            self.model.spaces.iter().filter(|s| s.id == space).count() == 1,
            "Ambiguous desktop space"
        );
        let machine = self.machine_of(&space);
        ensure!(attachment.is_none() || machine.is_none(), "External ADM sessions are local only");
        self.require_document(machine.as_deref()).map_err(anyhow::Error::msg)?;
        let peer = match machine.as_deref() {
            None => None,
            Some(machine) => Some(
                self.documents
                    .get(machine)
                    .and_then(|slot| slot.network_peer.clone())
                    .context("Remote desktop requires a paired machine")?,
            ),
        };
        let previous = attachment.as_ref().and_then(|target| {
            self.desktops.records.iter().find_map(|(pane, record)| {
                (record.attachment.as_ref() == Some(target)).then(|| pane.clone())
            })
        });
        let (pane, record) = if let Some(pane) = recover.or(previous.as_deref()) {
            ensure!(self.model.tab_of(pane).is_none(), "Desktop is already placed; use its pane to reconnect");
            let saved = self
                .desktops
                .records
                .get(pane)
                .context("No private desktop with this pane ID")?;
            ensure!(saved.attachment.is_none() || attachment.is_some(), "Use desktop.attach for external sessions");
            ensure!(
                saved.machine == machine && saved.peer == peer,
                "Recovery requires the desktop's original machine"
            );
            (pane.to_owned(), saved.clone())
        } else {
            let read = |key: &str, default| -> Result<u16> {
                if args[key].is_null() {
                    Ok(default)
                } else {
                    Ok(u16::try_from(args[key].as_u64().context("Invalid resolution")?)?)
                }
            };
            let record = Record {
                id: desktop::secret()?,
                machine: machine.clone(),
                peer,
                width: read("width", 1280)?,
                height: read("height", 720)?,
                attachment,
            };
            ensure!(record.valid(), "Desktop resolution exceeds the backend budget");
            let pane = self.model.fresh_id_on("p", machine.as_deref());
            self.desktops.records.insert(pane.clone(), record.clone());
            if let Err(error) = desktop::persist(&self.desktops.records, record.attachment.is_some()) {
                self.desktops.records.remove(&pane);
                return Err(error);
            }
            (pane, record)
        };
        let node = Node::block(pane.clone(), Content::Desktop { desktop: true });
        if place == "tab" {
            let tab = self.model.fresh_id_on("tb", machine.as_deref());
            let title = if record.attachment.is_some() { "External Desktop" } else { "Desktop" };
            self.model.add_tab(&space, Tab::with_pane(&tab, title, node));
            self.model.active = Some(space);
        } else {
            let target = target.context("No pane to split")?;
            ensure!(
                self.model
                    .split_with(&target, if place == "right" { Axis::Row } else { Axis::Column }, node),
                "No pane to split"
            );
        }
        self.model.focus_pane(&pane);
        self.save();
        self.flush_documents(false, window, cx);
        Ok((pane, record))
    }

    pub(super) fn desktop_new(
        &mut self,
        args: &Value,
        recover: Option<&str>,
        opening: Option<(String, Sender<Value>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let (pane, _) = self.place_desktop(args, recover, None, window, cx)?;
        self.start_desktop(&pane, recover.is_none(), opening, window, cx)?;
        self.sync(window, cx);
        Ok(json!({"pane":pane}))
    }

    pub(super) fn desktop_attach(
        &mut self,
        mut args: Value,
        reply: Option<Sender<Value>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let id = Self::owned(&args, "id").context("Choose a session ID from adm list")?;
        let (key, fallback) = if Self::arg(&args, "place").unwrap_or("tab") == "tab" {
            ("space", self.model.active.clone())
        } else {
            ("pane", self.model.focused_pane())
        };
        let destination = if args[key].is_null() {
            fallback.context("Open a local space before attaching a desktop")?
        } else {
            Self::owned(&args, key).context("Expected a pane or space ID")?
        };
        args[key] = json!(destination);
        let namespace = desktop::local_namespace()?;
        let discovery = cx.background_executor().spawn(async move { Attachment::discover(id, &namespace) });
        cx.spawn_in(window, async move |this, cx| {
            let discovered = discovery.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let result = discovered.and_then(|target| {
                    let (pane, _) = this.place_desktop(&args, None, Some(target), window, cx)?;
                    this.start_desktop(&pane, false, None, window, cx)?;
                    this.sync(window, cx);
                    Ok(json!({"pane":pane}))
                });
                if let Some(reply) = reply {
                    let _ = reply.send(result.unwrap_or_else(|error| json!({"error":format!("{error:#}")})));
                } else if let Err(error) = result {
                    this.command_error("desktop.attach", &format!("{error:#}"), window, cx);
                }
            });
        }).detach();
        Ok(())
    }

    pub(super) fn desktop_ipc(
        &mut self,
        request: Value,
        reply: Sender<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(request.to_string().len() < 128 * 1024, "Desktop request too large");
        let action = request["op"].as_str().context("Missing desktop operation")?;
        self.desktop_records()?;
        if action == "list" {
            let mut panes: BTreeMap<_, _> = self.desktops.records.iter().map(|(pane, record)| {
                let status = self.desktops.slots.get(pane).map(|slot| slot.state["status"].as_str().unwrap_or("unavailable")).unwrap_or("detached");
                let streaming = self.desktops.slots.get(pane).is_some_and(|slot| slot.image.is_some());
                (pane.clone(), json!({"pane":pane,"machine":record.machine,"status":status,"streaming":streaming,"placed":owner(&self.model,pane).is_some(),"external":record.attachment.is_some()}))
            }).collect();
            for space in &self.model.spaces {
                for node in space
                    .tabs
                    .iter()
                    .flat_map(|tab| tab.root.walk())
                    .filter(|node| desktop_node(node))
                {
                    panes.entry(node.id.clone()).or_insert_with(
                        || json!({"pane":node.id,"machine":space.machine,"status":"not owned here","placed":true}),
                    );
                }
            }
            let _ = reply.send(json!({"desktops":panes.into_values().collect::<Vec<_>>()}));
            return Ok(());
        }
        if action == "open" {
            self.desktop_new(&request, None, Some((desktop::secret()?, reply)), window, cx)?;
            return Ok(());
        }
        let pane = request["pane"].as_str().context("Specify --pane or HERDR_DESKTOP")?;
        let record = self
            .desktops
            .records
            .get(pane)
            .context("Desktop is not owned by this app")?;
        ensure!(record.attachment.is_none(), "External ADM sessions are human-only in Herdr");
        self.desktop_route(record)?;
        ensure!(
            owner(&self.model, pane).is_none_or(|space| space.machine == record.machine),
            "Desktop ownership mismatch"
        );
        if action == "attach" && !self.desktops.slots.contains_key(pane) {
            ensure!(
                owner(&self.model, pane).is_some(),
                "Recover this desktop into a pane before attaching"
            );
            self.start_desktop(pane, false, None, window, cx)?;
        }
        let slot = self
            .desktops
            .slots
            .get_mut(pane)
            .context("Desktop not connected; open the pane and reconnect")?;
        if action == "attach" {
            let who = request["agent"]
                .as_str()
                .filter(|who| !who.trim().is_empty() && who.len() <= 80 && !who.chars().any(char::is_control))
                .context("Provide a short agent name")?;
            let control = match request["mode"].as_str() {
                Some("control") => true,
                Some("observe") | None => false,
                _ => bail!("Invalid desktop grant mode"),
            };
            ensure!(slot.approval.is_none(), "A desktop approval is already pending");
            slot.approval = Some(Approval {
                who: who.into(),
                control,
                expires: Instant::now() + Duration::from_secs(45),
                reply,
            });
            let pane = pane.to_owned();
            let instance = slot.instance.clone();
            slot.tasks.push(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(45)).await;
                let _ = this.update_in(cx, |this, _, cx| {
                    let Some(slot) = this
                        .desktops
                        .slots
                        .get_mut(&pane)
                        .filter(|slot| slot.instance == instance)
                    else {
                        return;
                    };
                    if slot
                        .approval
                        .as_ref()
                        .is_some_and(|approval| Instant::now() >= approval.expires)
                    {
                        let _ = slot
                            .approval
                            .take()
                            .unwrap()
                            .reply
                            .send(json!({"error":"Desktop approval expired"}));
                        cx.notify();
                    }
                });
            }));
            self.command_error(
                "Desktop approval requested",
                "Open the desktop pane to approve or deny access.",
                window,
                cx,
            );
            cx.notify();
            return Ok(());
        }
        let grant = slot
            .grant
            .as_ref()
            .filter(|grant| request["token"] == grant.secret)
            .context("Desktop grant missing or revoked")?;
        if action == "detach" {
            slot.grant = None;
            if !slot.taking {
                slot.desktop.release();
            }
            let _ = reply.send(json!({"ok":true}));
            cx.notify();
            return Ok(());
        }
        ensure!(allowed(action), "Unknown desktop operation");
        ensure!(
            read_only(action) || (grant.control && !slot.taking),
            "Desktop input requires control and is suspended during human takeover"
        );
        if action == "close" {
            ensure!(
                grant.creator && request["confirm"] == true,
                "Only the creator may explicitly destroy this desktop; ask the person otherwise"
            );
        }
        self.desktop_work(pane, action, request["params"].clone(), Some(reply), window, cx)
    }

    fn desktop_work(
        &mut self,
        pane: &str,
        action: &str,
        params: Value,
        reply: Option<Sender<Value>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let slot = self.desktops.slots.get(pane).context("Desktop not connected")?;
        if matches!(action, "close" | "restart") {
            slot.desktop.release();
        }
        let (send, result) = async_channel::bounded(1);
        slot.desktop.submit(action, params, Some(send))?;
        let (pane, action, instance) = (pane.to_owned(), action.to_owned(), slot.instance.clone());
        cx.spawn_in(window, async move |this, cx| {
            let mut value = result.recv().await.unwrap_or_else(|_| json!({"error":"Desktop operation interrupted"}));
            if matches!(action.as_str(), "close" | "resize") || reply.is_none() {
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.desktops.slots.get(&pane).is_some_and(|slot| slot.instance == instance) { return; }
                    if action == "close" && value["ok"] == true {
                        if let Some(record) = this.desktops.records.remove(&pane)
                            && let Err(error) = desktop::persist(&this.desktops.records, false)
                        {
                            this.desktops.records.insert(pane.clone(), record);
                            value = json!({"error":format!("Desktop destroyed but ownership ledger could not be updated: {error}")});
                            return;
                        }
                        this.stop_desktop(&pane, window);
                        if owner(&this.model, &pane).is_some() {
                            this.model.remove_pane(&pane);
                            this.sync(window, cx);
                            this.flush_documents(false, window, cx);
                        }
                    }
                    if action == "resize" && value.get("error").is_none()
                        && let Some(record) = this.desktops.records.get_mut(&pane)
                        && let (Some(width),Some(height)) = (value["width"].as_u64(),value["height"].as_u64())
                    {
                        (record.width,record.height) = (width as u16,height as u16);
                        if let Err(error) = desktop::persist(&this.desktops.records, false) {
                            value = json!({"error":format!("Resize completed but resolution could not be saved: {error}")});
                        }
                    }
                    if reply.is_none() && let Some(error) = value["error"].as_str() { this.command_error("Desktop", error, window, cx); }
                });
            }
            if let Some(reply) = reply { let _ = reply.send(value); }
        }).detach();
        Ok(())
    }
}
