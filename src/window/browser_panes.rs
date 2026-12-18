//! Optional browser views belong to model panes, not to the current tab/layout.
use super::*;

#[cfg(all(feature = "browser", target_os = "linux"))]
use crate::browser::{BrowserEvent, BrowserOptions, BrowserPane};

#[cfg(all(feature = "browser", target_os = "linux"))]
pub(super) struct BrowserSlot {
    workspace: String,
    ephemeral: bool,
    machine: Option<String>,
    destination: Option<crate::mirror_sync::BrowserDestination>,
    url: String,
    pub view: Entity<BrowserPane>,
    _events: Subscription,
}

#[cfg(all(feature = "browser", target_os = "linux"))]
pub(super) struct ClearConfirmation {
    pub(super) overlay: String,
    workspace: String,
    name: String,
    core: Arc<Core>,
    version: u64,
    profile: crate::browser::ClearProfile,
}

// Model lookups take the first match. Browser slots and tab_mut must agree on
// one owner even when a local id looks like a machine-qualified remote id.
fn pane_owner<'a>(model: &'a Model, pane: &str) -> Result<(&'a crate::model::Space, &'a Tab), &'static str> {
    let mut owners = model.spaces.iter().flat_map(|space| {
        space.tabs.iter().map(move |tab| (space, tab))
    }).filter(|(_, tab)| tab.id == pane || tab.root.find(pane).is_some());
    let (space, tab) = owners.next().ok_or("no such browser pane")?;
    if owners.next().is_some()
        || model.spaces.iter().filter(|s| s.id == space.id).count() != 1
        || model.tabs().filter(|t| t.id == tab.id || t.root.find(&tab.id).is_some()).count() != 1
        || tab.root.walk().iter().filter(|node| node.id == pane).count() != 1
    {
        return Err("ambiguous browser pane ownership");
    }
    Ok((space, tab))
}

#[cfg(all(feature = "browser", target_os = "linux"))]
fn devtools_pane(model: &Model, shown: bool, args: &Value) -> Result<String, &'static str> {
    for key in ["pane", "tab"] {
        if args
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return Err("DevTools pane and tab must be strings");
        }
    }
    let focused = model.focused_pane().ok_or("no browser pane focused")?;
    let pane = args["pane"].as_str().unwrap_or(&focused);
    let (space, owner) = pane_owner(model, pane)?;
    if space.machine.is_some() {
        return Err("DevTools is only available for local browser tabs");
    }
    if !shown
        || pane != focused
        || model.active_space().map(|active| &active.id) != Some(&space.id)
        || model.active_tab().map(|active| &active.id) != Some(&owner.id)
    {
        return Err("DevTools requires the focused browser pane in the shown workspace tab");
    }
    let node = owner.shown().visible_blocks().into_iter().find(|node| node.id == pane);
    let Some(Content::Browser { tabs, url }) = node.and_then(|node| node.content()) else {
        return Err("DevTools requires a visible browser pane");
    };
    let mut tabs = tabs.clone();
    tabs.ensure(url);
    if args["tab"].as_str().is_some_and(|tab| tab != tabs.selected) {
        return Err("DevTools target is no longer the selected browser tab");
    }
    Ok(focused)
}

#[cfg(all(test, feature = "browser", target_os = "linux"))]
#[::core::prelude::v1::test]
fn devtools_rejects_cross_workspace_remote_hidden_and_stale_targets() {
    let mut model = Model::default();
    for (space, tab, pane) in [("one", "t1", "p1"), ("two", "t2", "p2")] {
        let url = "https://fixture.test".to_owned();
        let mut tabs = crate::browser_tabs::BrowserTabs::default();
        tabs.ensure(&url);
        tabs.insert("selected".into(), url.clone());
        let tab = Tab::with_pane(tab, tab, Node::block(pane, Content::Browser { url, tabs }));
        model.add_space(space, space, "", tab);
    }
    model.active = Some("one".into());
    assert_eq!(
        devtools_pane(&model, true, &json!({"tab":"selected"})),
        Ok("p1".into())
    );
    assert!(devtools_pane(&model, true, &json!({"pane":"p2"})).is_err());
    assert!(devtools_pane(&model, true, &json!({"tab":"initial"})).is_err());
    assert!(devtools_pane(&model, true, &json!({"pane":42})).is_err());
    assert!(devtools_pane(&model, false, &json!({})).is_err());

    model.space_mut("one").unwrap().machine = Some("remote".into());
    assert_eq!(
        devtools_pane(&model, true, &json!({})),
        Err("DevTools is only available for local browser tabs")
    );
}

#[cfg(all(feature = "browser", target_os = "linux"))]
fn targets_changed(current: &Model, next: &Model, pane: &str) -> bool {
    let targets = |model: &Model| {
        let content = model.tab_of(pane)?.root.find(pane)?.content()?;
        let Content::Browser { url, tabs } = content else { return None };
        let mut tabs = tabs.clone();
        tabs.ensure(url);
        Some(tabs)
    };
    let (Some(old), Some(new)) = (targets(current), targets(next)) else { return true };
    // Selection and ordering can change without retargeting a live page.
    old.items.iter().any(|before| {
        new.items.iter().any(|after| before.id == after.id && before.url != after.url)
    })
}

impl AppWindow {
    #[cfg(all(feature = "browser", target_os = "linux"))]
    pub(super) fn open_web_link(&mut self, url: &str, origin: crate::links::WebOrigin, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.web_link_command(url, origin)
            .and_then(|(name, args)| self.browser_command(name, &args, window, cx));
        match result {
            Ok(result) => self.run("pane.focus", json!({"pane":result["pane"]}), window, cx),
            Err(error) => self.command_error("Open link", &error, window, cx),
        }
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn web_link_command(&self, url: &str, origin: crate::links::WebOrigin) -> Result<(&'static str, Value), String> {
        let space = origin.space.as_deref().and_then(|id| self.model.space(id))
            .ok_or("No source space for browser link")?;
        if origin.remote != space.machine.is_some() {
            return Err("Browser link source changed machines".into());
        }
        let active = space.active_tab().ok_or("No tab for browser link")?;
        let source = origin.pane.or_else(|| active.focused_pane())
            .ok_or("No source pane for browser link")?;
        let (owner, _) = pane_owner(&self.model, &source)?;
        if owner.id != space.id { return Err("Browser link source moved".into()); }
        let is_browser = |node: &&Node| matches!(node.content(), Some(Content::Browser { .. }));
        let browser = active.shown().visible_blocks().into_iter().filter(is_browser)
            .max_by_key(|node| active.focused.as_ref() == Some(&node.id))
            .or_else(|| space.tabs.iter().flat_map(|tab| tab.root.panes()).find(is_browser));
        if let Some(browser) = browser {
            Ok(("browser.tab.new", json!({"pane":browser.id,"url":url})))
        } else {
            Ok(("browser.new", json!({"place":"right","pane":source,"url":url})))
        }
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn browser_destination(&self, machine: Option<&str>) -> Option<crate::mirror_sync::BrowserDestination> {
        self.documents.get(machine?)?.browser_destination.clone()
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn require_browser_route(&self, machine: Option<&str>) -> Result<(), String> {
        self.require_document(machine)?;
        if machine.is_some() && self.browser_destination(machine).is_none() {
            return Err("Remote Browser requires a registered SSH machine or paired Herdr Network machine.".into());
        }
        Ok(())
    }

    pub(super) fn discard_stale_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            let gone = self.browsers.iter().filter(|(pane, slot)| {
                !slot.belongs_to(&self.model, pane) || slot.destination != self.browser_destination(slot.machine.as_deref())
                    || (slot.machine.is_none() && self.remote_profile(&slot.workspace))
            }).map(|(pane, _)| pane.clone()).collect();
            self.close_browsers(gone, window, cx);
            self.check_browser_tab_drag(cx);
            self.browser_profiles.retain(|id, _| self.model.space(id).is_some());
            self.closed_browser_urls.retain(|id, _| self.model.space(id).is_some_and(|space| space.machine.is_none()));
            for space in self.model.spaces.iter().filter(|s| s.machine.is_some()) {
                browser_profiles::note_remote_profile(&mut self.browser_profiles, &space.id);
            }
        }
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        {
            let owned = self.model.tabs().into_iter().flat_map(|tab| tab.root.walk()).filter(|node| matches!(node.content(), Some(Content::Browser { .. }))).map(|node| node.id.clone()).collect();
            crate::browser_chrome::retain_states(&owned);
            let _ = (window, cx);
        }
    }

    /// Close removed/retargeted pages *before* installing a new machine document.
    pub(super) fn discard_replaced_browsers(&mut self, document: &crate::mirror::Document, machine: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            let mut next = Model::default();
            document.replace(&mut next, machine);
            let incoming = next.spaces.len();
            if !self.browsers.is_empty() {
                let retained = self.model.spaces.iter().filter(|space| space.machine.as_deref() != machine);
                next.spaces.extend(retained.cloned());
            }
            let gone = self.browsers.iter().filter(|(pane, slot)| {
                !slot.belongs_to(&next, pane)
                    || (slot.machine.as_deref() == machine && targets_changed(&self.model, &next, pane))
            }).map(|(pane, _)| pane.clone()).collect();
            self.close_browsers(gone, window, cx);
            if machine.is_some() {
                for space in &next.spaces[..incoming] {
                    browser_profiles::note_remote_profile(&mut self.browser_profiles, &space.id);
                }
            } else {
                // A click queued for the previous document cannot authorize its replacement.
                self.browser_profiles.retain(|_, access| !matches!(access.as_ref(), browser_profiles::Access::Review));
            }
        }
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        let _ = (document, machine, window, cx);
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    pub(super) fn browser_core_changing(&mut self, core: &Core, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_browser_tab_drag(cx);
        let next = browser_profiles::core_id(core);
        let same = !next.is_empty() && next == browser_profiles::core_id(&self.core);
        let stale = self.browsers.iter().filter(|(_, slot)| !same || slot.machine.is_some()).map(|(pane, _)| pane.clone()).collect();
        self.close_browsers(stale, window, cx);
        if same { return; }
        self.browser_profiles.clear();
        self.closed_browser_urls.clear();
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn close_browsers(&mut self, panes: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        for pane in panes {
            self.browser_tab_hitboxes.borrow_mut().remove(&pane);
            if let Some(slot) = self.browsers.remove(&pane) {
                // Frame references may retain the entity, so do not rely on Drop.
                slot.view.update(cx, |view, cx| view.close(window, cx));
                if slot.machine.is_none() && !self.browsers.values().any(|s| s.workspace == slot.workspace && s.machine.is_none()) {
                    crate::browser::disconnect(&slot.workspace);
                }
            }
        }
    }

    pub(super) fn clear_browser_data(&mut self, args: &Value, person: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        {
            let _ = (args, person, window, cx);
            Err("Browser unavailable: profile clearing requires the Linux browser build".into())
        }
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            if !person { return Err("Clear browser data from the workspace menu or a Herdr key binding".into()); }
            if let Some(token) = args.get("confirmation").filter(|value| !value.is_null()) {
                let pending = self.browser_clear_confirmation.as_ref().filter(|pending| {
                    token.as_str() == Some(pending.overlay.as_str())
                        && self.overlays.iter().any(|overlay| overlay.id == pending.overlay)
                }).ok_or("The browser data confirmation is no longer open")?;
                if args.get("space").is_some_and(|value| !value.is_null()) {
                    return Err("A browser data confirmation cannot change its workspace".into());
                }
                self.local_clear_target(&pending.workspace)?;
                let pending = self.browser_clear_confirmation.take().unwrap();
                self.close_overlay(&pending.overlay, window, cx);
                return self.start_browser_clear(pending, window, cx);
            }
            let id = Self::owned(args, "space").or_else(|| self.model.active.clone()).ok_or("No workspace selected")?;
            let space = self.local_clear_target(&id)?;
            if self.browser_clear_confirmation.is_some() || crate::browser::profile_clearing(&id) {
                return Err("A confirmation or browser data clear is already in progress".into());
            }
            let core = self.core.clone();
            let version = self.documents[""].version;
            let profile = crate::browser::ClearProfile::prepare(
                &file("browser-profiles"), &id, browser_profiles::core_id(&core),
            ).map_err(|error| format!("Cannot clear this local workspace profile: {error}"))?;
            let detail = format!(
                "This permanently deletes cookies, site storage and cache for {space}. You will be signed out. \
                 Its browser tabs reopen at their saved URLs; other workspaces and temporary profiles are not cleared."
            );
            let overlay = mods::new_overlay_id();
            let spec = json!({"mod":"confirm", "kind":"dialog", "width":400, "height":245,
                "props":{"title":"Clear workspace browser data?", "detail":detail,
                    "confirm_label":"Clear browser data", "command_closes":true,
                    "command":{"name":"browser.clear_data", "args":{"confirmation":overlay}}}});
            self.browser_clear_confirmation = Some(ClearConfirmation {
                overlay: overlay.clone(), workspace: id, name: space, core, version, profile,
            });
            self.open_overlay(overlay, spec, window, cx);
            Ok(json!({"asked":"confirmation"}))
        }
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn start_browser_clear(&mut self, pending: ClearConfirmation, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        let ClearConfirmation { workspace: id, name: space, core, version, profile, .. } = pending;
        if !Arc::ptr_eq(&self.core, &core) || self.documents[""].version != version {
            return Err("The local layout changed; reopen the confirmation".into());
        }
        let draining = profile.start().map_err(|error| error.to_string())?;
        let panes = self.browsers.iter().filter(|(_, slot)| {
            slot.workspace == id && slot.machine.is_none() && !slot.ephemeral
        }).map(|(pane, _)| pane.clone()).collect();
        self.close_browsers(panes, window, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let started = Instant::now();
            let result = loop {
                if draining.release_context() {
                    break draining.clear_disk(&executor).await.map_err(|error| error.to_string());
                }
                if started.elapsed() >= Duration::from_secs(20) {
                    break Err("Browser pages did not finish closing; no files were cleared".into());
                }
                executor.timer(Duration::from_millis(10)).await;
            };
            drop(draining);
            let _ = this.update_in(cx, |this, window, cx| {
                this.browser_profiles.remove(&id);
                match result {
                    Ok(()) => this.layout_notice("Browser data cleared", &space, window, cx),
                    Err(error) => this.command_error("Clear browser data", &error, window, cx),
                }
                cx.notify();
            });
        }).detach();
        Ok(json!({"pending":true}))
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn local_clear_target(&self, id: &str) -> Result<String, String> {
        self.require_document(None)?;
        let mut spaces = self.model.spaces.iter().filter(|space| space.id == id);
        let space = spaces.next().ok_or("No such workspace")?;
        if spaces.next().is_some() || space.machine.is_some() {
            return Err("Only an unambiguous local workspace browser profile can be cleared".into());
        }
        Ok(self.model.space_name(space, &home()))
    }

    /// Reconcile ownership even for hidden pages; instantiate only visible panes.
    /// Explicitly close stale pages before any replacement is created.
    pub(super) fn prepare_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            self.discard_stale_browsers(window, cx);
            let mut visible = Vec::new();
            if self.shows_tab() && let Some(space) = self.model.active_space() && let Some(tab) = space.active_tab() {
                for node in tab.shown().visible_blocks() {
                    let Some(Content::Browser { url, tabs }) = node.content() else { continue };
                    if pane_owner(&self.model, &node.id).is_err() { continue; }
                    visible.push((node.id.clone(), space.id.clone(), space.machine.clone(), url.clone(), tabs.clone()));
                }
            }
            for (pane, slot) in &self.browsers {
                let shown = visible.iter().any(|(id, _, _, _, _)| id == pane);
                slot.view.update(cx, |view, cx| {
                    let copy = self.copies.get(&format!("{pane}#browser"));
                    view.set_chrome(copy.and_then(|c| c.root.clone()), copy.map_or(0, |c| c.id), cx);
                    view.set_can_reopen(self.can_reopen_browser_tab(&slot.workspace, slot.ephemeral, slot.machine.as_deref()), cx);
                    if !shown { view.set_visible(false, window, cx); }
                    if let Some(Content::Browser { url, tabs }) = self.model.tab_of(pane).and_then(|t|t.root.find(pane)).and_then(|n|n.content()) {
                        // Cached chrome may not lay out again when the app redraws its drag preview.
                        if let Some(hits) = self.browser_tab_hitboxes.borrow_mut().get_mut(pane) {
                            hits.retain(|id, _| (id == "initial" && tabs.is_empty()) || tabs.items.iter().any(|tab| &tab.id == id));
                        }
                        view.sync_tabs(tabs.clone(), url, window, cx);
                    }
                    view.set_visible(shown, window, cx);
                });
            }
            for (pane, workspace, machine, url, tabs) in visible {
                let targets = self.browser_move_targets(&pane);
                if let Some(view) = self.ensure_browser_slot(&pane, workspace, machine, url, tabs, window, cx) {
                    view.update(cx, |view, cx| view.set_move_targets(targets, cx));
                }
            }
        }
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        let _ = (window, cx);
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn ensure_browser_slot(
        &mut self, pane: &str, workspace: String, machine: Option<String>, url: String,
        tabs: crate::browser_tabs::BrowserTabs, window: &mut Window, cx: &mut Context<Self>,
    ) -> Option<Entity<BrowserPane>> {
        if let Some(slot) = self.browsers.get_mut(pane) {
            slot.url = url;
            return Some(slot.view.clone());
        }
        let destination = self.browser_destination(machine.as_deref());
        let ephemeral = tabs.ephemeral;
        let options = BrowserOptions {
            workspace: workspace.clone(), pane: pane.to_owned(), url: url.clone(), tabs,
            profile_root: mods::app_dir().join("browser-profiles"), remote: machine.is_some(),
            remote_machine: destination.clone(), remote_core: destination.as_ref().map(|_| self.core.clone()),
        };
        let runtime = self.runtime.clone()?;
        if machine.is_none() && !ephemeral && !self.local_browser_allowed(&workspace) { return None; }
        let view = cx.new(|cx| BrowserPane::new(options, runtime, window, cx));
        let can_reopen = self.can_reopen_browser_tab(&workspace, ephemeral, machine.as_deref());
        view.update(cx, |view, cx| view.set_can_reopen(can_reopen, cx));
        if let Some(copy) = self.copies.get(&format!("{pane}#browser")) {
            view.update(cx, |view, cx| view.set_chrome(copy.root.clone(), copy.id, cx));
        }
        let target = pane.to_owned();
        let events = cx.subscribe_in(&view, window, move |this, source, event: &BrowserEvent, window, cx| {
            // A queued event from an old owner/session must never update its replacement.
            if !this.browsers.get(&target).is_some_and(|slot|
                slot.view == *source && slot.belongs_to(&this.model, &target)) { return; }
            this.browser_page_event(&target, source, event, window, cx);
        });
        if self.model.focused_pane().as_deref() == Some(pane) && self.focus.is_focused(window)
            && !self.overlays.iter().any(|o| o.kind.modal_keys()) {
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.browsers.insert(pane.into(), BrowserSlot { workspace, ephemeral, machine, destination, url, view: view.clone(), _events: events });
        Some(view)
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn browser_page_event(&mut self, pane: &str, source: &Entity<BrowserPane>, event: &BrowserEvent,
        window: &mut Window, cx: &mut Context<Self>) {
        let Ok((space, owner)) = pane_owner(&self.model, pane) else { return };
        let owner_id = owner.id.clone();
        let popup_id = match event {
            BrowserEvent::PopupReady { .. } => {
                if space.machine.is_some() || self.require_document(None).is_err() || !self.shows_tab()
                    || self.model.active.as_deref() != Some(space.id.as_str())
                    || space.active_tab().is_none_or(|active| active.id != owner_id
                        || !active.shown().visible_blocks().iter().any(|node| node.id == pane)) { return; }
                Some(self.model.fresh_id("bt"))
            }
            BrowserEvent::PopupClosed { tab } => {
                if space.machine.is_some() || !source.read(cx).popup_closed(tab) { return; }
                let reply = self.reply.take();
                let result = self.browser_tab_command("browser.tab.close", &json!({"pane":pane,"tab":tab}), window, cx);
                self.reply = reply;
                if let Err(error) = result { tracing::warn!(%error, "could not remove closed browser popup"); return; }
                self.save();
                self.publish(cx);
                self.flush_documents(false, window, cx);
                cx.notify();
                return;
            }
            BrowserEvent::Navigated { .. } => None,
        };
        let Some(node) = self.model.tab_mut(&owner_id).and_then(|tab| tab.root.find_mut(pane)) else { return };
        let Kind::Block { content: Content::Browser { url: saved, tabs } } = &mut node.kind else { return };
        tabs.ensure(saved);
        match event {
            BrowserEvent::Navigated { tab, url } => {
                if !source.read(cx).owns_navigation(tab, url) { return; }
                let Some(item) = tabs.items.iter_mut().find(|item| &item.id == tab) else { return };
                item.url = url.clone();
            }
            BrowserEvent::PopupReady { tab } => {
                let Some(id) = popup_id else { return };
                if !source.update(cx, |view, cx| view.adopt_popup(tab, id, tabs, window, cx)) { return; }
            }
            BrowserEvent::PopupClosed { .. } => unreachable!(),
        }
        if let Some(url) = tabs.url() {
            *saved = url.into();
            if let Some(slot) = self.browsers.get_mut(pane) { slot.url = saved.clone(); }
        }
        self.save();
        self.publish(cx);
        self.flush_documents(false, window, cx);
        cx.notify();
    }

    pub(super) fn browser_chrome_instance(&self, pane: &str, url: &str) -> (String, Instance) {
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        let mut tabs = self.model.tab_of(pane).and_then(|t|t.root.find(pane)).and_then(|n| match n.content() { Some(Content::Browser { tabs, .. }) => Some(tabs.clone()), _ => None }).unwrap_or_default();
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        tabs.ensure(url);
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        crate::browser_chrome::publish_state(pane, json!({
            "selected_tab":tabs.selected, "active_tab":tabs.selected,
            "tabs":tabs.items.iter().map(|t|json!({"id":t.id,"url":t.url,"title":t.url,"favicon":null,"loading":false,"loaded":false,"visible":false,"browser_id":null,"frame_copies":0,"frame_uploads":0})).collect::<Vec<_>>(),
            "pane": pane, "workspace": self.model.space_of(pane).map(|s| s.id.as_str()).unwrap_or(""),
            "url": url, "loading": false, "can_back": false, "can_forward": false,
            "remote": self.model.space_of(pane).is_some_and(|s| s.machine.is_some()),
            "closed": false, "available": false,
            "owner": null, "can_open_link_in_tab": false, "context": null,
            "clipboard_available": false, "clipboard_pending": false, "clipboard_transport_busy": false,
            "clipboard_request": null, "clipboard_outcome": "unavailable", "clipboard_error": null,
            "error": "Browser unavailable: requires the optional Linux browser build and runtime.",
        }));
        let _ = url;
        (format!("{pane}#browser"), Instance { name: self.person.browser_chrome.clone(), props: json!({"pane":pane}) })
    }

    pub(super) fn render_browser(&self, pane: &str, cx: &mut Context<Self>) -> AnyElement {
        if let Err(reason) = pane_owner(&self.model, pane) {
            return div().size_full().child(reason).into_any_element();
        }
        let pane = pane.to_owned();
        let chrome_slot = format!("{pane}#browser");
        // The chrome slot is synthetic: render_slot cannot select its owning
        // model pane. Keep selection outside *all* branches, including errors
        // and feature-off placeholders, and above controls that consume clicks.
        let target = pane.clone();
        let frame = div().size_full()
            // Native BrowserPane mounts ShellRoot directly rather than through
            // render_slot. Its address editor and page need the ordinary mod
            // context too, using the copy actually loaded, not a stale setting.
            .when_some(self.copies.get(&chrome_slot), |el, copy| el.key_context(format!("Mod mod = {}", copy.inst.name).as_str()))
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                if pane_owner(&this.model, &target).is_err() { return; }
                if this.focused_pane.as_deref() != Some(target.as_str()) {
                    // A blank/error view has no focusable child. Release the
                    // neighboring terminal so render cannot reselect it; an
                    // input or native page clicked below takes focus normally.
                    this.focus.focus(window, cx);
                }
                this.model.focus_pane(&target);
                this.focused_pane = Some(target.clone());
                this.synced_model_pane = this.model.focused_pane();
                this.focused_block = None;
                this.publish(cx);
                this.save();
                cx.notify();
            }));
        #[cfg(all(feature = "browser", target_os = "linux"))]
        if let Some(notice) = self.profile_notice(&pane, cx) {
            return frame.child(notice).into_any_element();
        }
        let copy = self.copies.get(&chrome_slot);
        if copy.is_some_and(|copy| copy.root.is_none()) {
            return frame.child(self.render_slot(&chrome_slot, cx)).into_any_element();
        }
        #[cfg(all(feature = "browser", target_os = "linux"))]
        if let Some(slot) = self.browsers.get(&pane) {
            return frame.child(slot.view.clone()).into_any_element();
        }
        if copy.is_some() { return frame.child(self.render_slot(&chrome_slot, cx)).into_any_element(); }
        frame.child("Browser unavailable: requires the optional Linux browser build and runtime.").into_any_element()
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn can_reopen_browser_tab(&self, workspace: &str, ephemeral: bool, machine: Option<&str>) -> bool {
        !ephemeral && machine.is_none()
            && self.closed_browser_urls.get(workspace).and_then(crate::browser_tabs::ClosedUrls::latest).is_some()
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    pub(super) fn remember_closed_browser_urls(&mut self, pane: &str) {
        let Ok((space, owner)) = pane_owner(&self.model, pane) else { return };
        if space.machine.is_some() { return; }
        let Some(Content::Browser { url, tabs }) = owner.root.find(pane).and_then(Node::content) else { return };
        if tabs.ephemeral { return; }
        let mut tabs = tabs.clone();
        tabs.ensure(url);
        let urls = self.closed_browser_urls.entry(space.id.clone()).or_default();
        for item in tabs.items.iter().filter(|item| item.id != tabs.selected) {
            urls.record(&item.url);
        }
        if let Some(url) = tabs.url() { urls.record(url); }
    }

    fn browser_tab_command(&mut self, name: &str, args: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        for key in ["pane", "tab", "url"] {
            if args.get(key).is_some_and(|v|!v.is_null() && !v.is_string()) { return Err(format!("{name} {key} must be a string")); }
        }
        let pane = Self::owned(args, "pane").or_else(|| self.model.focused_pane()).ok_or("no browser pane focused")?;
        let (space, owner_tab) = pane_owner(&self.model, &pane)?;
        let reopen = name == "browser.tab.reopen";
        if name == "browser.tab.new" || reopen {
            #[cfg(all(feature = "browser", target_os = "linux"))]
            self.require_browser_route(space.machine.as_deref())?;
            #[cfg(not(all(feature = "browser", target_os = "linux")))]
            return Err("Browser unavailable: new pages require the optional Linux browser build and runtime".into());
        }
        let machine = space.machine.clone();
        self.require_document(machine.as_deref())?;
        #[cfg(all(feature = "browser", target_os = "linux"))]
        let workspace = space.id.clone();
        #[cfg(all(feature = "browser", target_os = "linux"))]
        Self::require_browser_not_clearing(space, owner_tab, &pane)?;
        let tab = owner_tab.id.clone();
        // Only this exact browser-only final workspace may skip the terminal
        // confirmation. Never authorize closing a space containing any terminal.
        let empty_browser_space = (space.tabs.len() == 1
            && space.tabs[0].root.panes().len() == 1
            && space.tabs[0].root.terminals().is_empty()
            && space.tabs[0].root.walk().iter().all(|node|node.content().is_none_or(|content|matches!(content, Content::Browser { .. }))))
            .then(|| space.id.clone());
        let id = self.model.fresh_id("bt");
        let node = self.model.tab_mut(&tab).and_then(|t| t.root.find_mut(&pane)).ok_or("no such browser pane")?;
        let closable = node.closable();
        let Kind::Block { content: Content::Browser { url, tabs } } = &mut node.kind else { return Err("target is not a browser pane".into()) };
        let mut next = tabs.clone();
        next.ensure(url);
        let target = match name {
            "browser.tab.next" | "browser.tab.prev" => {
                let count = next.items.len();
                let current = next.items.iter().position(|tab| tab.id == next.selected)
                    .ok_or("no selected browser tab")?;
                let step = if name == "browser.tab.next" { 1 } else { count - 1 };
                next.items[(current + step) % count].id.clone()
            }
            _ => Self::arg(args, "tab").unwrap_or(&next.selected).to_owned(),
        };
        #[cfg(all(feature = "browser", target_os = "linux"))]
        let closed_url = if name == "browser.tab.close" && machine.is_none() && !next.ephemeral {
            next.items.iter().find(|item| item.id == target).map(|item| item.url.clone())
        } else { None };
        let ok = match name {
            #[cfg(all(feature = "browser", target_os = "linux"))]
            "browser.tab.reopen" => {
                if machine.is_some() || next.ephemeral {
                    return Err("Reopen Closed Tab is available only in a local workspace browser pane".into());
                }
                let empty = "No recently closed browser tabs in this workspace";
                let recent = self.closed_browser_urls.get_mut(&workspace).ok_or(empty)?;
                next.insert(id.clone(), recent.latest().ok_or(empty)?.to_owned());
                recent.consume();
                true
            }
            "browser.tab.new" => {
                let input = Self::arg(args, "url").unwrap_or(&self.person.browser_url);
                next.insert(id.clone(), settings::browser::target(input, &self.person.browser_search)); true
            }
            "browser.tab.select" | "browser.tab.next" | "browser.tab.prev" => next.select(&target),
            "browser.tab.close" => {
                #[cfg(all(feature = "browser", target_os = "linux"))]
                let opener = (next.selected == target).then(|| {
                    self.browsers.get(&pane)?.view.read(cx).popup_opener(&target)
                }).flatten();
                let closed = next.close(&target);
                #[cfg(all(feature = "browser", target_os = "linux"))]
                if closed && let Some(opener) = opener { next.select(opener); }
                closed
            },
            "browser.tab.move" => {
                let index = args.get("index").and_then(Value::as_u64).ok_or("browser.tab.move index must be a nonnegative integer")?;
                next.move_to(&target, index as usize)
            }
            _ => false,
        };
        if !ok { return Err("no such browser tab".into()); }
        if next.items.is_empty() && !closable { return Err("this browser pane is not closable".into()); }
        if next.items.is_empty() {
            // Keep the original durable list until the owning pane is gone.
            // A failed nested close must neither regenerate an initial tab nor
            // be overwritten by this command's successful-looking result.
            if let Some(space) = empty_browser_space {
                self.dispatch("space.close", &json!({"id":space,"confirmed":true}), false, window, cx);
            } else {
                self.dispatch("pane.close", &json!({"pane":pane}), false, window, cx);
            }
            if let Some(error) = self.reply.take().and_then(|v|v.get("error").and_then(Value::as_str).map(str::to_owned)) {
                return Err(error);
            }
            if self.model.tab_of(&pane).is_some() { return Err("browser pane was not closed".into()); }
        } else {
            *url = next.url().unwrap().into();
            *tabs = next;
            #[cfg(all(feature = "browser", target_os = "linux"))]
            {
                if let Some(url) = closed_url {
                    self.closed_browser_urls.entry(workspace).or_default().record(&url);
                }
                self.reconcile_browser_selection(&pane, window, cx);
            }
        }
        Ok(json!({"pane":pane,"tab":if name == "browser.tab.new" || reopen { id } else { target }}))
    }

    /// Resolve model selection before any selected-page operation, without
    /// creating a browser or making a hidden pane visible. Context-menu/async
    /// entrypoints must use this before capturing their native page identity.
    #[cfg(all(feature = "browser", target_os = "linux"))]
    pub(super) fn reconcile_browser_selection(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<BrowserPane>> {
        self.discard_stale_browsers(window, cx);
        let Content::Browser { url, tabs } = self.model.tab_of(pane)?.root.find(pane)?.content()? else { return None };
        let view = self.browsers.get(pane)?.view.clone();
        view.update(cx, |view, cx| view.sync_tabs(tabs.clone(), url, window, cx));
        Some(view)
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn browser_move_targets(&self, pane: &str) -> Vec<(String, String)> {
        let Ok((space, tab)) = pane_owner(&self.model, pane) else { return Vec::new() };
        let Some(source) = tab.root.find(pane).filter(|node| workspace_browser(node)) else { return Vec::new() };
        if space.machine.is_some() || (!source.closable() && model_browser_tabs(source).is_some_and(|tabs| tabs.items.len() == 1)) {
            return Vec::new();
        }
        space.tabs.iter().enumerate().flat_map(|(position, tab)| {
            tab.root.visible_blocks().into_iter().filter(|node| workspace_browser(node)).enumerate()
                .filter(|(_, node)| node.id != pane && pane_owner(&self.model, &node.id).is_ok())
                .map(move |(index, node)| {
                    let label = node.title.clone().unwrap_or_else(|| format!("Browser {}", index + 1));
                    (node.id.clone(), format!("{}. {} · {label}", position + 1, tab.name))
                })
        }).collect()
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn move_browser_tab(&mut self, args: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        if args.get("pane").is_some_and(|value| !value.is_null() && !value.is_string()) {
            return Err("Browser tab source pane must be a string".into());
        }
        let pane = Self::owned(args, "pane").or_else(|| self.model.focused_pane()).ok_or("no browser pane focused")?;
        let target = Self::arg(args, "target").ok_or("Browser tab move needs a target pane")?;
        let tab = match args.get("tab") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(id.as_str()),
            _ => return Err("Browser tab id must be a string".into()),
        };
        self.transfer_browser_tab(&pane, tab, target, None, window, cx)
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    pub(super) fn transfer_browser_tab(
        &mut self, pane: &str, tab: Option<&str>, target: &str, edge: Option<crate::layout::Edge>,
        window: &mut Window, cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        use crate::layout::Edge;
        let (space, source_tab) = pane_owner(&self.model, pane)?;
        let (target_space, target_tab) = pane_owner(&self.model, target)?;
        if space.id != target_space.id || space.machine != target_space.machine {
            return Err("Browser tabs cannot move across workspaces or machines".into());
        }
        if space.machine.is_some() { return Err("Moving remote browser tabs is not supported".into()); }
        self.require_document(None)?;
        Self::require_browser_not_clearing(space, source_tab, pane)?;
        let source_node = source_tab.root.find(&pane).ok_or("no source browser pane")?;
        let target_node = target_tab.root.visible_blocks().into_iter().find(|node| node.id == target)
            .ok_or("Browser tab target is hidden")?;
        if !workspace_browser(source_node) || (edge.is_none() && (pane == target || !workspace_browser(target_node))) {
            return Err("Select a different browser pane using the same workspace profile".into());
        }
        if edge.is_some() && !target_node.is_pane() { return Err("No pane to split".into()); }
        let workspace = space.id.clone();
        let mut from = model_browser_tabs(source_node).unwrap();
        let source_id = tab.unwrap_or(&from.selected).to_owned();
        let mut item = from.remove(&source_id).ok_or("no such browser tab")?;
        if from.items.is_empty() && (!source_node.closable() || pane == target) {
            return Err("The source pane cannot be left empty here".into());
        }
        let mut to = if edge.is_some() { Default::default() } else { model_browser_tabs(target_node).unwrap() };
        if to.items.iter().any(|tab| tab.id == item.id) {
            // Legacy URL-only panes all have an `initial` tab.
            item.id = self.model.fresh_id("bt");
        }
        let destination = if edge.is_some() { self.model.fresh_id("p") } else { target.to_owned() };
        let id = item.id.clone();
        let target_tabs = to.clone();
        let url = item.url.clone();
        to.selected = id.clone();
        to.items.push(item);

        let source_view = self.reconcile_browser_selection(pane, window, cx);
        self.reconcile_browser_selection(&destination, window, cx);
        let target_view = if source_view.is_some() {
            let seed = if edge.is_some() { &to } else { &target_tabs };
            Some(self.ensure_browser_slot(&destination, workspace, None, seed.url().unwrap().into(), seed.clone(), window, cx)
                .ok_or("Browser target profile is unavailable; tab was not moved")?)
        } else { None };
        if let Some(edge) = edge {
            let axis = if matches!(edge, Edge::Left | Edge::Right) { Axis::Row } else { Axis::Column };
            let node = Node::block(destination.clone(), Content::Browser { url, tabs: to });
            if !self.model.split_with(target, axis, node) {
                self.close_browsers(vec![destination], window, cx);
                return Err("Browser split target is no longer available".into());
            }
            if matches!(edge, Edge::Left | Edge::Top) {
                // split_with always inserts after the existing pane.
                let _ = self.model.swap_panes(&destination, target);
            }
        } else {
            write_browser_tabs(&mut self.model, &destination, to);
        }
        if let Some((source, dest)) = source_view.zip(target_view)
            && let Some(page) = source.update(cx, |view, cx| view.take_local_page(&source_id, window, cx))
        {
            dest.update(cx, |view, cx| view.receive_local_page(&id, page, window, cx));
        }
        if from.items.is_empty() {
            self.model.remove_pane(pane);
            self.close_browsers(vec![pane.into()], window, cx);
        } else {
            write_browser_tabs(&mut self.model, pane, from);
            self.reconcile_browser_selection(pane, window, cx);
        }
        self.model.focus_pane(&destination);
        self.focused_block = None;
        self.focused_pane = None;
        self.agent = None;
        self.reconcile_browser_selection(&destination, window, cx);
        Ok(json!({"pane":destination,"tab":id}))
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    fn require_browser_not_clearing(space: &crate::model::Space, tab: &Tab, pane: &str) -> Result<(), String> {
        if space.machine.is_none() && crate::browser::profile_clearing(&space.id)
            && matches!(tab.root.find(pane).and_then(Node::content), Some(Content::Browser { tabs, .. }) if !tabs.ephemeral)
        {
            return Err("Workspace browser data is being cleared".into());
        }
        Ok(())
    }

    pub(super) fn browser_command(&mut self, name: &str, args: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        if name.starts_with("browser.tab.") && name != "browser.tab.move_to_pane" {
            return self.browser_tab_command(name, args, window, cx);
        }
        #[cfg(not(all(feature = "browser", target_os = "linux")))]
        { let _ = (name, args, window, cx); Err("Browser unavailable: requires the optional Linux browser build and runtime".into()) }
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            if name == "browser.tab.move_to_pane" { return self.move_browser_tab(args, window, cx); }
            if name == "browser.devtools" {
                let pane = devtools_pane(&self.model, self.shows_tab(), args)?;
                let view = self.reconcile_browser_selection(&pane, window, cx)
                    .ok_or("DevTools requires a live local browser page")?;
                view.update(cx, |view, cx| view.open_devtools(window, cx))?;
                return Ok(json!({"pane":pane}));
            }
            if name == "browser.new" {
                let place = Self::arg(args, "place").unwrap_or("tab");
                if !matches!(place, "tab" | "right" | "down") { return Err("browser.new place is tab, right or down".into()); }
                let url = match args.get("url") {
                    None | Some(Value::Null) => self.person.browser_url.as_str(),
                    Some(Value::String(url)) => url,
                    _ => return Err("browser.new url must be a string".into()),
                };
                let url = settings::browser::target(url, &self.person.browser_search);
                let target = Self::owned(args, "pane").or_else(|| self.model.focused_pane());
                let space = if place == "tab" {
                    Self::owned(args, "space").or_else(|| self.model.active.clone())
                } else {
                    if Self::arg(args, "space").is_some() { return Err("browser.new space is only valid with place tab".into()); }
                    let (owner, _) = pane_owner(&self.model, target.as_deref().ok_or("no pane to split")?)?;
                    Some(owner.id.clone())
                }.ok_or("no space yet: make one first (space.new)")?;
                let owner = self.model.space(&space).ok_or_else(|| format!("no space {space:?}"))?;
                if self.model.spaces.iter().filter(|s| s.id == space).count() != 1 { return Err("ambiguous browser workspace".into()); }
                let machine = owner.machine.clone();
                self.require_browser_route(machine.as_deref())?;
                let pane = self.model.fresh_id_on("p", machine.as_deref());
                let mut tabs = crate::browser_tabs::BrowserTabs::default();
                match Self::arg(args, "profile") {
                    Some("ephemeral") => { tabs.ephemeral = true; tabs.ensure(&url); }
                    Some("workspace") if machine.is_some() => return Err("Remote tabs require ephemeral profiles".into()),
                    None | Some("workspace") => {}
                    _ => return Err("Expected ephemeral or workspace profile".into()),
                }
                if machine.is_none() && !tabs.ephemeral && crate::browser::profile_clearing(&space) {
                    return Err("Workspace browser data is being cleared".into());
                }
                let node = Node::block(pane.clone(), Content::Browser { url, tabs });
                if place == "tab" {
                    let tab = self.model.fresh_id_on("tb", machine.as_deref());
                    self.model.add_tab(&space, Tab::with_pane(&tab, "Browser", node));
                    self.model.active = Some(space.clone());
                    return Ok(json!({"space":space,"tab":tab,"pane":pane}));
                }
                let target = target.ok_or("no pane to split")?;
                self.model.split_with(&target, if place == "right" { Axis::Row } else { Axis::Column }, node);
                return Ok(json!({"pane":pane}));
            }
            let pane = Self::owned(args, "pane").or_else(|| self.model.focused_pane()).ok_or("no browser pane focused")?;
            if matches!(name, "browser.copy" | "browser.cut" | "browser.paste" | "browser.address_context" | "browser.context_action") && self.model.focused_pane().as_deref() != Some(pane.as_str()) {
                return Err("Clipboard/menu owner is no longer the focused pane".into());
            }
            let (space, owner_tab) = pane_owner(&self.model, &pane)?;
            Self::require_browser_not_clearing(space, owner_tab, &pane)?;
            if space.machine.is_some() { self.require_browser_route(space.machine.as_deref())?; }
            // sync() alone does not render. Queued select/new + page actions
            // must never reach the formerly selected native browser/frame.
            let tab = owner_tab.id.clone();
            self.reconcile_browser_selection(&pane, window, cx);
            let node = self.model.tab_mut(&tab).and_then(|t| t.root.find_mut(&pane)).ok_or("no such browser pane")?;
            let Kind::Block { content: Content::Browser { url, tabs } } = &mut node.kind else { return Err("target is not a browser pane".into()) };
            if name == "browser.navigate" {
                let input = Self::arg(args, "url").ok_or("browser.navigate url must be a string")?;
                *url = settings::browser::target(input, &self.person.browser_search);
                tabs.ensure(url);
                if let Some(item) = tabs.items.iter_mut().find(|t|t.id == tabs.selected) { item.url = url.clone(); }
                if let Some(slot) = self.browsers.get_mut(&pane) {
                    slot.url = url.clone();
                    slot.view.update(cx, |view, cx| view.navigate(url.clone(), window, cx));
                }
                return Ok(json!({"pane":pane}));
            }
            let slot = self.browsers.get(&pane).ok_or("browser has not been shown yet; show its tab first")?;
            if matches!(name, "browser.copy" | "browser.cut" | "browser.paste") {
                slot.view.update(cx, |view, cx| view.edit(name.trim_start_matches("browser."), window, cx))?;
                return Ok(json!({"pane":pane}));
            }
            if name == "browser.address_context" {
                let owner = Self::arg(args, "owner").ok_or("browser.address_context requires owner")?;
                let selection = args.get("selection").and_then(Value::as_bool).unwrap_or(false);
                slot.view.update(cx, |view, cx| view.address_context(owner, selection, window, cx))
                    .inspect_err(|reason| tracing::warn!(%reason, "trusted browser address-menu request rejected"))?;
                return Ok(json!({"pane":pane}));
            }
            if name == "browser.context_action" {
                let token = Self::arg(args, "token").ok_or("browser.context_action requires token")?;
                let action = Self::arg(args, "action").ok_or("browser.context_action requires action")?;
                if action == "open_link_new_tab" {
                    let url = slot.view.update(cx, |view, cx| view.take_context_link(token, window, cx))?;
                    return self.browser_tab_command("browser.tab.new", &json!({"pane":pane,"url":url}), window, cx);
                }
                slot.view.update(cx, |view, cx| view.context_action(token, action, window, cx))?;
                return Ok(json!({"pane":pane}));
            }
            slot.view.update(cx, |view, cx| match name {
                "browser.back" => view.back(window, cx),
                "browser.forward" => view.forward(window, cx),
                "browser.reload" => view.reload(window, cx),
                "browser.stop" => view.stop(window, cx),
                "browser.focus_address" => view.focus_address(window, cx),
                _ => unreachable!(),
            });
            Ok(json!({"pane":pane}))
        }
    }
}

#[cfg(all(feature = "browser", target_os = "linux"))]
pub(super) fn workspace_browser(node: &Node) -> bool {
    matches!(node.content(), Some(Content::Browser { tabs, .. }) if !tabs.ephemeral)
}

#[cfg(all(feature = "browser", target_os = "linux"))]
pub(super) fn model_browser_tabs(node: &Node) -> Option<crate::browser_tabs::BrowserTabs> {
    let Content::Browser { url, tabs } = node.content()? else { return None; };
    let mut tabs = tabs.clone();
    tabs.ensure(url);
    Some(tabs)
}

#[cfg(all(feature = "browser", target_os = "linux"))]
fn write_browser_tabs(model: &mut Model, pane: &str, next: crate::browser_tabs::BrowserTabs) {
    let tab = model.tab_of(pane).expect("validated browser owner").id.clone();
    let node = model.tab_mut(&tab).and_then(|tab| tab.root.find_mut(pane)).expect("validated browser pane");
    let Kind::Block { content: Content::Browser { url, tabs } } = &mut node.kind else { unreachable!() };
    *url = next.url().unwrap().into();
    *tabs = next;
}

/// A browser/address editor keeps ordinary editing keys, but must not hide the
/// person's explicit global/layout shortcuts behind its own editing bindings.
#[cfg(all(feature = "browser", target_os = "linux"))]
#[derive(Default)]
pub(super) struct BrowserKeys {
    bindings: Vec<(String, KeyBinding, String)>,
    pending: Vec<Keystroke>,
    pending_focus: Option<FocusHandle>,
    since: Option<Instant>,
}

#[cfg(all(feature = "browser", target_os = "linux"))]
impl BrowserKeys {
    pub fn reload(&mut self, cx: &gpui::App) {
        self.pending.clear();
        self.pending_focus = None;
        let defaults: Value = serde_json::from_str(crate::keys::DEFAULTS).expect("valid shipped keys");
        let mut keys = crate::keys::listing();
        // Last match wins. An unchanged global is a fallback, not a user override.
        keys.sort_by_key(|(section, key, action)| match section.as_str() {
            "global" if defaults["global"][key].as_str() == Some(action) => 0,
            "browser" => 1,
            "global" => 2,
            _ => 3,
        });
        self.bindings = keys.into_iter().filter_map(|(section, keys, action)| {
            if !matches!(section.as_str(), "global" | "browser") && !section.starts_with("layout:") {
                return None;
            }
            let binding = KeyBinding::load_with_dummy_mapper(&keys, Box::new(ShellAction::new(action.clone())), None, false, None, cx.platform_info().os).ok()?;
            Some((section, binding, action))
        }).collect();
    }

    fn action(&mut self, key: &Keystroke, layout: &str) -> (bool, Option<String>) {
        if self.since.is_some_and(|since| since.elapsed() > Duration::from_secs(1)) { self.pending.clear(); }
        self.pending.push(key.clone());
        let matches = |pending: &[Keystroke]| self.bindings.iter().rev().find_map(|(section, binding, action)| {
            if section.strip_prefix("layout:").is_some_and(|name| name != layout) { return None; }
            binding.match_keystrokes(pending).map(|more| (more, action.clone()))
        });
        let mut matched = matches(&self.pending);
        if matched.is_none() && self.pending.len() > 1 {
            matched = matches(std::slice::from_ref(key));
            self.pending = vec![key.clone()];
        }
        self.since = Some(Instant::now());
        match matched {
            Some((true, _)) => (true, None),
            Some((false, action)) => {
                self.pending.clear();
                // These mean terminal passthrough, not application shortcuts.
                if action == "terminal" || action.starts_with("send:") { (false, None) }
                else { (true, Some(action)) }
            }
            None => { self.pending.clear(); (false, None) }
        }
    }
}

#[cfg(all(feature = "browser", target_os = "linux"))]
impl AppWindow {
    pub(super) fn install_browser_keys(&mut self, cx: &mut Context<Self>) -> Subscription {
        self.browser_keys.reload(cx);
        let this = cx.entity().downgrade();
        cx.intercept_keystrokes(move |event, window, cx| {
            let _ = this.update(cx, |this, cx| {
                let mods = &event.keystroke.modifiers;
                let canceled_drag = event.keystroke.key == "escape" && this.cancel_browser_tab_drag(cx);
                if event.keystroke.key == "escape" && mods.control && mods.shift && !mods.alt && !mods.platform {
                    let mut revoked = false;
                    for slot in this.browsers.values() {
                        revoked |= slot.view.update(cx, |view,cx| view.revoke_all(cx));
                    }
                    if revoked { cx.stop_propagation(); return; }
                }
                if canceled_drag { cx.stop_propagation(); return; }
                let keys = &mut this.browser_keys;
                if keys.pending_focus.take().is_some_and(|focus| !focus.is_focused(window)) {
                    keys.pending.clear();
                }
                let Some((pane, slot)) = this.browsers.iter().find(|(_, slot)| {
                    slot.view.read(cx).focus_handle(cx).contains_focused(window, cx)
                }) else { return };
                let (matched, action) = keys.action(&event.keystroke, &this.layout_name);
                if !keys.pending.is_empty() { keys.pending_focus = window.focused(cx); }
                if !matched {
                    if event.keystroke.key == "tab"
                        && slot.view.update(cx, |view, cx| view.local_page_tab(mods, window, cx))
                    {
                        cx.stop_propagation();
                    }
                    return;
                }
                cx.stop_propagation();
                let Some(action) = action else { return };
                let (name, mut args) = if let Ok(value) = serde_json::from_str(&action) {
                    match (crate::keys::CommandBinding { value }).command() {
                        Ok(command) => command,
                        Err(error) => return this.command_error("Key binding", &error, window, cx),
                    }
                } else {
                    (action, Value::Null)
                };
                // Keyboard focus can move before the model selection catches up.
                if (name.starts_with("browser.tab.") || name == "browser.focus_address")
                    && !name.contains(':') && args["pane"].is_null() {
                    args["pane"] = json!(pane);
                }
                this.run_key(&name, args, window, cx);
            });
        })
    }
}

#[cfg(all(feature = "browser", target_os = "linux"))]
impl BrowserSlot {
    pub(super) fn belongs_to(&self, model: &Model, pane: &str) -> bool {
        pane_owner(model, pane).is_ok_and(|(space, tab)| {
            space.id == self.workspace && space.machine == self.machine
                && matches!(tab.root.find(pane).and_then(Node::content), Some(Content::Browser { tabs, .. }) if self.ephemeral == tabs.ephemeral)
        })
    }
}
