mod accessibility;
mod agents;
mod devtools;
mod files;
mod home;
mod input;
mod remote;
use super::{bridge::Callbacks, surface::Geometry};
use cef::{ImplBrowser, ImplBrowserHost, ImplFrame};
use gpui::{prelude::*, *};
use herdr_shell::{ShellRoot, ShellRuntime};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

pub struct BrowserOptions {
    pub workspace: String,
    pub pane: String,
    pub url: String,
    pub tabs: crate::browser_tabs::BrowserTabs,
    pub profile_root: PathBuf,
    pub remote: bool,
    pub remote_machine: Option<crate::mirror_sync::BrowserDestination>,
    pub remote_core: Option<Arc<crate::hc::Core>>,
}
pub enum BrowserEvent {
    Navigated { tab: String, url: String },
    PopupReady { tab: String },
    PopupClosed { tab: String },
}
impl EventEmitter<BrowserEvent> for BrowserPane {}
#[derive(Default)]
struct Surface {
    image: Option<Arc<RenderImage>>,
    bounds: Bounds<Pixels>,
}
pub(crate) struct InactivePage {
    uploads: u64,
    surface: Rc<RefCell<Surface>>,
    shared: Arc<Callbacks>,
    browser: Option<cef::Browser>,
    viewer: Option<remote::Viewer>,
    status: super::bridge::LoadStatus,
    geometry: Geometry,
    url: String,
    error: Option<String>,
}

impl InactivePage {
    fn blank(options: &BrowserOptions, url: &str) -> Self {
        Self {
            uploads: 0,
            surface: Rc::new(RefCell::new(Surface::default())),
            shared: BrowserPane::page_callbacks(options, true),
            browser: None,
            viewer: None,
            status: Default::default(),
            geometry: Default::default(),
            url: url.into(),
            error: None,
        }
    }
}

struct AddressContext {
    token: u64,
    owner: super::context_menu::Identity,
    focus: FocusHandle,
    selection: bool,
}
struct ClipboardOperation {
    id: super::clipboard_shuttle::TransactionId,
    owner: super::clipboard_shuttle::OwnerStamp,
    operation: super::clipboard_shuttle::Operation,
    frame: super::context_menu::Identity,
}
pub struct BrowserPane {
    agents: std::collections::HashMap<String,agents::Session>,
    file_prompt_open: bool,
    file_notice: Option<(String, bool)>,
    devtools: Option<devtools::DevTools>,
    clipboard: Option<ClipboardOperation>,
    clipboard_ready: bool,
    clipboard_busy: bool,
    clipboard_outcome: &'static str,
    clipboard_error: Option<String>,
    editing_generation: u64,
    page_context: Option<super::context_menu::PageContext>,
    address_context: Option<AddressContext>,
    can_open_link_in_tab: bool,
    can_reopen_tab: bool,
    move_targets: Vec<(String, String)>,
    uploads: u64,
    tabs: crate::browser_tabs::BrowserTabs,
    inactive: std::collections::HashMap<String, InactivePage>,
    options: BrowserOptions,
    pointer: input::Pointer,
    preedit: Option<(usize, std::ops::Range<usize>)>,
    surface: Rc<RefCell<Surface>>,
    shared: Arc<Callbacks>,
    browser: Option<cef::Browser>,
    viewer: Option<remote::Viewer>,
    focus: FocusHandle,
    page_focus: FocusHandle,
    accessibility: Option<super::accessibility::Projection>,
    closed: bool,
    visible: bool,
    status: super::bridge::LoadStatus,
    page_view: Entity<crate::browser_chrome::NativePage>,
    home: Option<Entity<home::Home>>,
    chrome: Option<Entity<ShellRoot>>,
    chrome_runtime: Rc<ShellRuntime>,
    chrome_copy: u64,
    geometry: Geometry,
    url: String,
    error: Option<String>,
}
impl BrowserPane {
    pub fn new(mut options: BrowserOptions, runtime: Rc<ShellRuntime>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release_in(window, |this, window, _| {
            this.evict_inactive_images(window);
            this.begin_close();
            if let Some(image) = this.surface.borrow_mut().image.take() {
                let _ = window.drop_image(image);
            }
        })
        .detach();
        // The root owns shortcut containment, but programmatic pane activation
        // must target the actual page input descendant rather than that ancestor.
        let focus = cx.focus_handle();
        let page_focus = cx.focus_handle();
        cx.on_focus(&focus, window, |this, window, cx| {
            if !this.closed {
                this.page_focus.focus(window, cx);
            }
        })
        .detach();
        cx.on_focus(&page_focus, window, |this, _, _| {
            this.shared.take_focus.store(0, Ordering::Release);
            this.shared.editing_active.store(true, Ordering::Release);
            if let Some(host) = this.host() {
                host.set_focus(1);
            }
        })
        .detach();
        cx.on_blur(&page_focus, window, |this, _, cx| {
            this.shared.forget_file_gesture();
            this.shared.take_focus.store(0, Ordering::Release);
            this.invalidate_editing();
            this.refresh_chrome(cx);
            if let Some(host) = this.host() {
                host.set_focus(0);
            }
        })
        .detach();
        if !options.remote {
            cx.observe_window_activation(window, |this, window, _| {
                if !window.is_window_active() {
                    this.invalidate_editing();
                    if let Some(host) = this.host() { host.set_focus(0); }
                } else if this.visible && this.page_focus.is_focused(window) {
                    this.shared.editing_active.store(true, Ordering::Release);
                    if let Some(host) = this.host() { host.set_focus(1); }
                }
            }).detach();
            cx.observe_window_bounds(window, |this, _, _| {
                this.cancel_ime();
                this.cancel_pointer();
            }).detach();
        }
        tracing::info!(workspace = %options.workspace, pane = %options.pane, remote = options.remote, "native browser pane constructed");
        options.tabs.ensure(&options.url);
        let url = crate::settings::browser_target(options.tabs.url().unwrap_or(&options.url));
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let Some(view) = view.upgrade() else {
                    break;
                };
                if cx
                    .update_window_entity(&view, |view, window, cx| {
                        view.tick(window, cx);
                        view.closed
                    })
                    .unwrap_or(true)
                {
                    break;
                }
            }
        })
        .detach();
        let owner = cx.entity().downgrade();
        let page_view = cx.new(|_| crate::browser_chrome::NativePage(owner));
        let view = Self {
            agents: Default::default(),
            file_prompt_open: false,
            file_notice: None,
            devtools: None,
            uploads: 0,
            tabs: options.tabs.clone(),
            inactive: Default::default(),
            shared: Self::page_callbacks(&options, false),
            options,
            pointer: Default::default(),
            preedit: None,
            surface: Rc::new(RefCell::new(Surface::default())),
            browser: None,
            viewer: None,
            focus,
            page_focus,
            accessibility: None,
            closed: false,
            visible: true,
            status: super::bridge::LoadStatus::default(),
            page_view,
            home: None,
            chrome: None,
            chrome_runtime: runtime,
            chrome_copy: 0,
            geometry: Geometry::default(),
            url,
            error: None,
            clipboard: None,
            clipboard_ready: false,
            clipboard_busy: false,
            clipboard_outcome: "idle",
            clipboard_error: None,
            editing_generation: 0,
            page_context: None,
            address_context: None,
            can_open_link_in_tab: true,
            can_reopen_tab: false,
            move_targets: Vec::new(),
        };
        view.publish_chrome();
        view
    }
    fn page_callbacks(options: &BrowserOptions, hidden: bool) -> Arc<Callbacks> {
        Callbacks::page((!options.remote).then(|| options.workspace.clone()), hidden, None)
    }

    pub fn adopt_popup(&mut self, source: &str, id: String, tabs: &mut crate::browser_tabs::BrowserTabs,
        window: &mut Window, cx: &mut Context<Self>) -> bool {
        use super::popup::{self, Page};
        if self.closed || self.options.remote || !self.visible || self.tabs.selected != source {
            return false;
        }
        let Some(browser) = self.live_browser() else { return false };
        let Some(request) = popup::take(browser) else { return false };
        if tabs.selected != source || tabs.url() != Some(&self.url) {
            popup::discard(request);
            return false;
        }
        let (browser, shared) = match request.page {
            Page::Native(page) if !page.shared.closed.load(Ordering::Acquire) => (page.browser, page.shared),
            Page::Link => {
                let shared = Self::page_callbacks(&self.options, true);
                match super::create_page(&self.options, shared.clone(), &request.url) {
                    Ok(Some(browser)) => {
                        if let Some(host) = browser.host() { host.was_hidden(1); }
                        (browser, shared)
                    }
                    Ok(None) => return false,
                    Err(error) => { tracing::warn!(%error, "could not open in-page tab"); return false; }
                }
            }
            _ => return false,
        };
        self.inactive.insert(id.clone(), InactivePage {
            uploads: 0, surface: Default::default(), shared, browser: Some(browser), viewer: None,
            geometry: Default::default(), status: Default::default(), url: request.url.clone(), error: None,
        });
        tabs.insert(id, request.url);
        if request.background { tabs.select(source); }
        self.sync_tabs(tabs.clone(), tabs.url().unwrap_or("about:blank"), window, cx);
        true
    }

    pub fn popup_closed(&self, tab: &str) -> bool {
        let shared = if self.tabs.selected == tab { &self.shared }
            else if let Some(page) = self.inactive.get(tab) { &page.shared }
            else { return false };
        shared.popup_opener.is_some() && shared.closed.load(Ordering::Acquire)
    }

    pub fn popup_opener(&self, tab: &str) -> Option<&str> {
        if self.tabs.selected != tab { return None; }
        let opener = self.shared.popup_opener?;
        self.inactive.iter().find_map(|(id, page)| {
            page.browser.as_ref().filter(|browser| browser.identifier() == opener && browser.is_valid() != 0)
                .map(|_| id.as_str())
        })
    }

    fn evict_inactive_images(&self, window: &mut Window) {
        for page in self.inactive.values() {
            if let Some(image) = page.surface.borrow_mut().image.take() { let _ = window.drop_image(image); }
        }
    }
    fn close_inactive(page: InactivePage) {
        page.shared.invalidate_editing();
        page.shared.hidden.store(true, Ordering::Release);
        page.shared.closing.store(true, Ordering::Release);
        page.shared.close_files();
        page.shared.mailbox.close();
        if let Some(browser) = page.browser.filter(|_| !page.shared.closed.load(Ordering::Acquire)) {
            browser.stop_load();
            if let Some(host) = browser.host() { host.set_focus(0); host.close_browser(1); }
        }
    }
    /// Reconcile the durable tab list without recreating any loaded page. Only
    /// the selected page is ever eligible for creation or frame upload.
    pub fn sync_tabs(&mut self, mut tabs: crate::browser_tabs::BrowserTabs, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        tabs.ensure(url);
        if self.closed { return; }
        let changed = self.tabs != tabs;
        if tabs.selected != self.tabs.selected {
            self.close_devtools(window, cx);
            self.home = None;
            // Revoke capabilities BEFORE swapping the native browser/callback owner.
            self.invalidate_editing();
            let was_visible = self.visible;
            self.set_visible(false, window, cx);
            let next = self.inactive.remove(&tabs.selected)
                .unwrap_or_else(|| InactivePage::blank(&self.options, tabs.url().unwrap_or(url)));
            let old = self.swap_page(next);
            self.inactive.insert(self.tabs.selected.clone(), old);
            self.tabs = tabs.clone();
            self.set_visible(was_visible, window, cx);
            crate::mods::deliver_command_to(self.chrome_copy, "navigated");
        }
        let removed: Vec<_> = self.inactive.keys().filter(|id| !tabs.items.iter().any(|t| &t.id == *id)).cloned().collect();
        for id in removed {
            self.revoke_agent(&id);
            if let Some(page) = self.inactive.remove(&id) {
                if let Some(image) = page.surface.borrow_mut().image.take() { let _ = window.drop_image(image); }
                Self::close_inactive(page);
            }
        }
        self.tabs = tabs;
        if self.tabs.url().is_some_and(|url| url != self.url) {
            self.navigate(self.tabs.url().unwrap().into(), window, cx);
        }
        if changed { self.refresh_chrome(cx); cx.notify(); }
    }
    fn swap_page(&mut self, next: InactivePage) -> InactivePage {
        let page = InactivePage {
            uploads: std::mem::replace(&mut self.uploads, next.uploads),
            surface: std::mem::replace(&mut self.surface, next.surface),
            shared: std::mem::replace(&mut self.shared, next.shared),
            viewer: std::mem::replace(&mut self.viewer, next.viewer),
            browser: std::mem::replace(&mut self.browser, next.browser),
            status: std::mem::replace(&mut self.status, next.status),
            geometry: std::mem::replace(&mut self.geometry, next.geometry),
            url: std::mem::replace(&mut self.url, next.url),
            error: std::mem::replace(&mut self.error, next.error),
        };
        self.editing_generation = self.shared.editing_generation.load(Ordering::Acquire);
        self.file_notice = self.shared.download_notice();
        page
    }

    pub(crate) fn take_local_page(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<InactivePage> {
        if self.closed || self.options.remote || self.options.tabs.ephemeral { return None; }
        self.revoke_agent(tab);
        if tab != self.tabs.selected {
            let page = self.inactive.remove(tab)?;
            page.shared.invalidate_editing();
            return Some(page);
        }
        self.invalidate_editing();
        self.set_visible(false, window, cx);
        self.home = None;
        Some(self.swap_page(InactivePage::blank(&self.options, "about:blank")))
    }

    pub(crate) fn receive_local_page(&mut self, tab: &str, page: InactivePage, window: &mut Window, cx: &mut Context<Self>) {
        debug_assert!(!self.closed && !self.options.remote && !self.options.tabs.ephemeral);
        if self.tabs.selected == tab {
            // A new split already models this tab, but hasn't opened a CEF page.
            debug_assert!(self.browser.is_none() && self.viewer.is_none());
            let was_visible = self.visible;
            self.set_visible(false, window, cx);
            self.swap_page(page);
            self.set_visible(was_visible, window, cx);
            self.refresh_chrome(cx);
        } else {
            let previous = self.inactive.insert(tab.into(), page);
            debug_assert!(previous.is_none());
        }
    }

    /// Hidden pages retain their last atlas image and process lifecycle/navigation
    /// events, but do not create browsers, accept paint copies or upload images.
    pub fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.visible == visible {
            return;
        }
        tracing::info!(pane = %self.options.pane, tab = %self.tabs.selected, visible, "native browser pane visibility changed");
        if !visible { self.invalidate_editing(); }
        self.visible = visible;
        self.shared.hidden.store(!visible, Ordering::Release);
        if let Some(host) = self.host() {
            host.was_hidden(i32::from(!visible));
            if visible {
                host.was_resized();
                host.invalidate(cef::PaintElementType::VIEW);
                if window.is_window_active() && self.page_focus.is_focused(window) {
                    self.shared.editing_active.store(true, Ordering::Release);
                    host.set_focus(1);
                }
            } else {
                host.set_focus(0);
            }
        }
        if !visible {
            if let Some(viewer) = &self.viewer { viewer.hide(); }
            self.shared.abandon_file_prompt();
            self.close_devtools(window, cx);
            self.clear_accessibility(cx);
            self.shared.take_focus.store(0, Ordering::Release);
            self.shared.mailbox.take();
        }
        self.publish_chrome();
        cx.notify();
    }
    /// Explicit ownership teardown: frame references may keep this entity alive.
    /// CEF's runtime registry retains the browser only until OnBeforeClose.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.evict_inactive_images(window);
        self.clear_accessibility(cx);
        self.begin_close();
        self.chrome = None;
        if let Some(image) = self.surface.borrow_mut().image.take() {
            let _ = window.drop_image(image);
        }
        cx.notify();
    }
    fn begin_close(&mut self) {
        if self.closed {
            return;
        }
        self.invalidate_editing();
        self.closed = true;
        self.devtools = None;
        self.accessibility = None;
        self.agents.clear();
        if self.options.tabs.ephemeral && !self.options.remote { super::release_memory_context(&self.options.pane); }
        self.viewer = None;
        self.home = None;
        for (_, page) in self.inactive.drain() {
            Self::close_inactive(page);
        }
        crate::browser_chrome::remove(&self.options.pane);
        self.shared.hidden.store(true, Ordering::Release);
        self.shared.closing.store(true, Ordering::Release);
        self.shared.close_files();
        self.shared.mailbox.close();
        if let Ok(mut navigated) = self.shared.navigated.lock() {
            navigated.take();
        }
        if let Some(browser) = self.browser.take().filter(|_| !self.shared.closed.load(Ordering::Acquire)) {
            browser.stop_load();
            if let Some(host) = browser.host() {
                host.set_focus(0);
                host.close_browser(1);
            }
        }
    }
    pub fn current_url(&self) -> String {
        self.url.clone()
    }
    pub fn owns_navigation(&self, tab: &str, url: &str) -> bool {
        !self.closed
            && self.tabs.items.iter().any(|item| item.id == tab && item.url == url)
    }
    pub fn navigate(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.close_devtools(window, cx);
        self.user_takeover(cx);
        self.invalidate_editing();
        self.shared.abandon_file_prompt();
        self.clear_accessibility(cx);
        // A completed load may still be waiting for the next UI tick.
        if let Ok(mut pending) = self.shared.navigated.lock() { pending.take(); }
        self.home = None;
        self.url = crate::settings::browser_target(&url);
        if self.options.remote {
            self.error = None;
            if self.url == "about:blank" {
                self.viewer = None;
                self.status = Default::default();
            } else if let Some(viewer) = &mut self.viewer {
                viewer.event(serde_json::json!({"type":"navigate", "url":self.url}));
                self.status.loading = true;
            }
            self.page_view.update(cx, |_, cx| cx.notify());
        }
        if let Some(tab) = self.tabs.items.iter_mut().find(|t|t.id == self.tabs.selected) { tab.url = self.url.clone(); }
        self.refresh_chrome(cx);
        crate::mods::deliver_command_to(self.chrome_copy, "navigated");
        if let Some(frame) = self.live_browser().and_then(|b| b.main_frame()) {
            frame.load_url(Some(&self.url.as_str().into()));
        }
        cx.notify();
    }
    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_devtools(window, cx);
        self.user_takeover(cx);
        self.invalidate_editing();
        self.shared.abandon_file_prompt();
        self.refresh_chrome(cx);
        self.clear_accessibility(cx);
        self.remote_command("back");
        if let Some(b) = self.live_browser() {
            b.go_back();
        }
    }
    pub fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_devtools(window, cx);
        self.user_takeover(cx);
        self.invalidate_editing();
        self.shared.abandon_file_prompt();
        self.refresh_chrome(cx);
        self.clear_accessibility(cx);
        self.remote_command("forward");
        if let Some(b) = self.live_browser() {
            b.go_forward();
        }
    }
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_devtools(window, cx);
        self.user_takeover(cx);
        if self.options.remote && self.error.take().is_some() {
            self.page_view.update(cx, |_, cx| cx.notify());
        }
        if let Some(home) = &self.home {
            home.update(cx, |home, cx| home.refresh(cx));
            return;
        }
        self.invalidate_editing();
        self.shared.abandon_file_prompt();
        self.refresh_chrome(cx);
        self.clear_accessibility(cx);
        self.remote_command("reload");
        if let Some(b) = self.live_browser() {
            b.reload();
        }
    }
    pub fn stop(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.user_takeover(cx);
        self.remote_command("stop");
        if let Some(b) = self.live_browser() {
            b.stop_load();
        }
    }
    pub fn focus_address(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || !self.visible {
            return;
        }
        self.invalidate_editing();
        if let Some(host) = self.host() {
            host.set_focus(0);
        }
        self.refresh_chrome(cx);
        crate::mods::deliver_command_to(self.chrome_copy, "focus_address");
        cx.notify();
    }
    pub fn set_can_reopen(&mut self, can_reopen: bool, cx: &mut Context<Self>) {
        if self.can_reopen_tab != can_reopen {
            self.can_reopen_tab = can_reopen;
            self.refresh_chrome(cx);
        }
    }

    pub fn set_move_targets(&mut self, targets: Vec<(String, String)>, cx: &mut Context<Self>) {
        if self.move_targets != targets {
            self.move_targets = targets;
            self.refresh_chrome(cx);
        }
    }

    fn publish_chrome(&self) {
        crate::browser_chrome::publish(&self.options.pane, serde_json::json!({
            "pane": self.options.pane, "workspace": self.options.workspace,
            "url": self.url, "loading": self.status.loading,
            "selected_tab": self.tabs.selected, "active_tab": self.tabs.selected,
            "tabs": self.tabs.items.iter().map(|tab| {
                let status = if tab.id == self.tabs.selected { Some(&self.status) } else { self.inactive.get(&tab.id).map(|p| &p.status) };
                serde_json::json!({"id":tab.id,"url":tab.url,"title":status.map(|s|s.title.as_str()).filter(|s|!s.is_empty()).unwrap_or(&tab.url),"loading":status.is_some_and(|s|s.loading),"favicon":status.and_then(|s|s.favicon.asset.as_ref()),
                    "loaded":if tab.id == self.tabs.selected { self.browser.is_some() || self.viewer.is_some() } else { self.inactive.get(&tab.id).is_some_and(|p|p.browser.is_some() || p.viewer.is_some()) },
                    "visible":tab.id == self.tabs.selected && self.visible,
                    "browser_id":if tab.id == self.tabs.selected { self.browser.as_ref().map(|b|b.identifier()) } else { self.inactive.get(&tab.id).and_then(|p|p.browser.as_ref()).map(|b|b.identifier()) },
                    "frame_copies":if tab.id == self.tabs.selected { self.shared.mailbox.counts().0 } else { self.inactive.get(&tab.id).map_or(0, |p|p.shared.mailbox.counts().0) },
                    "frame_uploads":if tab.id == self.tabs.selected { self.uploads } else { self.inactive.get(&tab.id).map_or(0,|p|p.uploads) }})
            }).collect::<Vec<_>>(),
            "can_back": self.status.can_back, "can_forward": self.status.can_forward,
            "remote": self.options.remote, "remote_machine": self.options.workspace.split_once('/').filter(|_| self.options.remote).map(|(machine, _)| machine), "closed": self.closed, "available": true,
            "error": self.error.as_ref().or(self.status.error.as_ref()),
            "owner": self.browser.as_ref().map(|browser| browser.identifier().to_string()),
            "can_open_link_in_tab": self.can_open_link_in_tab,
            "can_reopen_tab": self.can_reopen_tab,
            "move_targets": self.move_targets,
            "can_drag_tabs": !self.closed && !self.options.remote && !self.options.tabs.ephemeral,
            "clipboard_available": !self.closed && !self.options.remote && self.browser.is_some() && super::clipboard_available(),
            "clipboard_pending": self.clipboard.is_some(),
            "clipboard_transport_busy": super::clipboard_busy(),
            "clipboard_request": self.clipboard.as_ref().map(|pending| pending.id.get().to_string()),
            "clipboard_outcome": self.clipboard_outcome,
            "clipboard_error": self.clipboard_error,
            "context": self.page_context.as_ref().map(|menu| serde_json::json!({
                "source": "page", "token": menu.token.to_string(), "link": menu.link, "selection": menu.selection,
                "editable": menu.editable, "can_copy": menu.can_copy,
                "can_cut": menu.can_cut, "can_paste": menu.can_paste,
            })).or_else(|| self.address_context.as_ref().map(|menu| serde_json::json!({
                "source": "address", "token": menu.token.to_string(), "link": "", "selection": "",
                "editable": true, "can_copy": menu.selection, "can_cut": menu.selection, "can_paste": true,
            }))),
        }), self.page_view.downgrade());
    }
    /// Chrome is an ordinary app-owned mod copy, including hot reload and close.
    pub fn replace_chrome_runtime(&mut self, runtime: Rc<ShellRuntime>) {
        self.invalidate_editing();
        self.chrome = None;
        self.chrome_copy = 0;
        self.chrome_runtime = runtime;
        self.publish_chrome();
    }

    pub fn set_chrome(&mut self, root: Option<Entity<ShellRoot>>, copy: u64, cx: &mut Context<Self>) {
        if self.chrome_copy == copy { return; }
        self.invalidate_editing();
        self.chrome = root;
        self.chrome_copy = copy;
        self.refresh_chrome(cx);
        crate::mods::deliver_command_to(copy, "navigated");
        cx.notify();
    }

    fn live_browser(&self) -> Option<&cef::Browser> {
        self.browser.as_ref().filter(|_| !self.closed && !self.shared.closed.load(Ordering::Acquire))
    }
    fn host(&self) -> Option<cef::BrowserHost> {
        self.live_browser()?.host()
    }
    fn input_host(&self) -> Option<cef::BrowserHost> {
        if self.shared.certificate_blocked() {
            return None;
        }
        self.host()
    }
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed { return; }
        self.tick_devtools(window, cx);
        self.agent_tick(cx);
        if self.options.remote {
            self.remote_tick(window, cx);
            return;
        }
        self.tick_files(window, cx);
        let mut changed = false;
        for (id, page) in &mut self.inactive {
            if page.shared.popup_opener.is_some() && page.shared.closed.load(Ordering::Acquire) {
                if page.browser.take().is_some() { cx.emit(BrowserEvent::PopupClosed { tab: id.clone() }); }
                continue;
            }
            if let Some(url) = page.shared.navigated.lock().ok().and_then(|mut n| n.take()) {
                page.url = url.clone();
                if let Some(tab) = self.tabs.items.iter_mut().find(|t| &t.id == id) { tab.url = url.clone(); }
                cx.emit(BrowserEvent::Navigated { tab: id.clone(), url });
                changed = true;
            }
            if let Ok(status) = page.shared.status.lock() {
                if *status != page.status { page.status = status.clone(); changed = true; }
            }
            page.shared.mailbox.take();
        }
        if changed { self.refresh_chrome(cx); cx.notify(); }
        if self.popup_closed(&self.tabs.selected) {
            if self.browser.take().is_some() { cx.emit(BrowserEvent::PopupClosed { tab: self.tabs.selected.clone() }); }
            return;
        }
        if self.error.is_some() { return; }
        if self.visible && self.browser.is_none() && self.url != "about:blank" {
            match super::create_page(&self.options, self.shared.clone(), &self.url) {
                Ok(browser) => {
                    if let Some(browser) = &browser { tracing::info!(pane = %self.options.pane, tab = %self.tabs.selected, browser_id = browser.identifier(), "browser tab live page created"); }
                    self.browser = browser;
                    if self.page_focus.is_focused(window) {
                        if let Some(host) = self.host() {
                            host.set_focus(1);
                        }
                    }
                    self.refresh_chrome(cx);
                }
                Err(error) => {
                    tracing::error!(pane = %self.options.pane, %error, "native browser page creation failed");
                    self.error = Some(error.to_string());
                    self.refresh_chrome(cx);
                    cx.notify();
                    return;
                }
            }
        }
        let geometry = *self
            .shared
            .geometry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.visible && geometry != self.geometry {
            self.cancel_ime();
            self.cancel_pointer();
            if let Some(host) = self.host() {
                if geometry.scale != self.geometry.scale {
                    host.notify_screen_info_changed();
                }
                host.was_resized();
            }
            self.geometry = geometry;
        }
        self.drain_page_focus(window, cx);
        self.drain_editing(window, cx);
        self.pump_drag();
        self.drain_clipboard(window, cx);
        let navigated = self.shared.navigated.lock().ok().and_then(|mut n| n.take());
        if let Some(url) = navigated {
            self.home = None;
            self.invalidate_editing();
            self.url = url.clone();
            if let Some(tab) = self.tabs.items.iter_mut().find(|t|t.id == self.tabs.selected) { tab.url = url.clone(); }
            self.refresh_chrome(cx);
            crate::mods::deliver_command_to(self.chrome_copy, "navigated");
            cx.emit(BrowserEvent::Navigated { tab: self.tabs.selected.clone(), url });
        }
        if self.browser.as_ref().is_some_and(super::popup::ready) {
            cx.emit(BrowserEvent::PopupReady { tab: self.tabs.selected.clone() });
        }
        let status = self.shared.status.lock().ok().map(|status| status.clone());
        if let Some(status) = status {
            if status != self.status {
                let certificate_changed = status.certificate_error != self.status.certificate_error;
                self.status = status;
                if certificate_changed { self.page_view.update(cx, |_, cx| cx.notify()); }
                self.refresh_chrome(cx);
                cx.notify();
            }
        }
        self.tick_accessibility(window, cx);
        while self.shared.mailbox.wake.try_recv().is_ok() {}
        if let Some(frame) = self.shared.mailbox.take() {
            if self.visible && geometry.accepts(frame.width, frame.height) {
                if let Some(started) = frame.copied_from {
                    super::perf::record(started, "local_ready", format_args!("serial={}", frame.serial));
                }
                self.upload(frame.width, frame.height, frame.bgra, window, cx);
            }
        }
        self.publish_chrome();
    }
    fn upload(&mut self, width: u32, height: u32, bgra: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let started = super::perf::start();
        if let Some(buffer) = image::RgbaImage::from_raw(width, height, bgra) {
            let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)]));
            let id = image.id;
            if let Some(old) = self.surface.borrow_mut().image.replace(image) {
                let _ = window.drop_image(old);
            }
            self.uploads += 1;
            self.page_view.update(cx, |_, cx| cx.notify());
            if let Some(started) = started {
                super::perf::record(started, "install", format_args!("image={id:?} width={width} height={height}"));
            }
        }
    }
    fn mouse(&self, point: Point<Pixels>, modifiers: u32) -> cef::MouseEvent {
        let origin = self.surface.borrow().bounds.origin;
        let (x, y) = self.geometry.local_point(
            point.x.into(),
            point.y.into(),
            origin.x.into(),
            origin.y.into(),
        );
        cef::MouseEvent { x, y, modifiers }
    }
}
impl BrowserPane {
    fn refresh_chrome(&self, cx: &mut Context<Self>) {
        self.publish_chrome();
        if let Some(root) = &self.chrome { let _ = self.chrome_runtime.refresh(root, cx); }
    }
    /// Materialized only inside a trusted mod's BrowserPage slot. No toolbar,
    /// address editor or surrounding layout is hardcoded here.
    pub fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.closed || self.error.is_some() { return div().into_any_element(); }
        if self.url == "about:blank" && self.visible && self.shared.popup_opener.is_none() {
            let route = self.options.remote.then(|| remote::Route::new(&self.options).map_err(|e| e.to_string()));
            let owner = cx.entity().downgrade();
            let home = self.home.get_or_insert_with(|| cx.new(|cx| home::Home::new(owner, route, window, cx)));
            return div().size_full().track_focus(&self.page_focus).child(home.clone()).into_any_element();
        }
        let pre = self.surface.clone();
        let paint = self.surface.clone();
        let shared = self.shared.clone();
        let local = !self.options.remote;
        let actions = Rc::new(RefCell::new(Vec::new()));
        let bindings = actions.clone();
        let owner = cx.entity().downgrade();
        let page_focus = self.page_focus.clone().tab_stop(!self.options.remote);
        let blocked = self.status.certificate_error;
        let content = div()
            .id("browser")
            .role(Role::WebView)
            .aria_label(if self.options.remote { "Remote browser page" } else { "Browser page" })
            .when_some(self.accessibility_tree(), |el, (projection, tree)| {
                el.a11y_synthetic_children(move |builder| {
                    tree.mount(projection, builder, &mut bindings.borrow_mut());
                })
            })
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&page_focus)
            .when(local, |el| el
                .on_any_mouse_down(cx.listener(Self::pointer_down))
                .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, _| {
                    this.pointer_modifiers_changed(event.modifiers);
                })))
            .when(!local, |mut el| {
                el.interactivity().on_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, _| {
                    if matches!(event.button, MouseButton::Left | MouseButton::Middle | MouseButton::Right) {
                        this.remote_pointer("up", event.position, pointer_modifiers(&event.modifiers, None), Some(event.button), None);
                    }
                }));
                el.on_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if !matches!(event.button, MouseButton::Left | MouseButton::Middle | MouseButton::Right) { return; }
                    this.user_takeover(cx);
                    if event.button != MouseButton::Middle {
                        if this.abandon_clipboard() { this.refresh_chrome(cx); }
                        this.dismiss_context(cx);
                    }
                    this.page_focus.focus(window, cx);
                    this.remote_pointer("down", event.position, pointer_modifiers(&event.modifiers, Some(event.button)), Some(event.button), None);
                }))
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                    this.remote_pointer("move", event.position, pointer_modifiers(&event.modifiers, event.pressed_button), None, None);
                }))
            })
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.user_takeover(cx);
                this.remote_pointer("wheel", event.position, pointer_modifiers(&event.modifiers, None), None, Some(event.delta.pixel_delta(px(20.))));
                if let Some(host) = this.input_host() {
                    let delta = event.delta.pixel_delta(px(20.));
                    host.send_mouse_wheel_event(
                        Some(&this.mouse(event.position, this.pointer.flags(&event.modifiers))),
                        f32::from(delta.x) as i32,
                        f32::from(delta.y) as i32,
                    );
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let taking_over = this.agent_active();
                this.user_takeover(cx);
                if event.keystroke.key == "escape" && (this.cancel_local_gesture() || taking_over) {
                    cx.stop_propagation();
                    return;
                }
                this.dismiss_context(cx);
                if this.options.remote {
                    this.remote_key(&event.keystroke, true);
                    return;
                }
                if let Some(command) = clipboard_shortcut(&event.keystroke.key, &event.keystroke.modifiers) {
                    if let Err(error) = this.edit(command, window, cx) {
                        this.clipboard_outcome = "failed";
                        this.clipboard_error = Some(error);
                        this.refresh_chrome(cx);
                    }
                    // Never let Busy/NotReady fall through to Chromium's stub.
                    cx.stop_propagation();
                    return;
                }
                let changes_selection = super::surface::logical_key(&event.keystroke.key)
                    .is_some_and(|code| !matches!(code, 16 | 17 | 18 | 91 | 92))
                    || event.keystroke.key_char.as_ref().is_some_and(|text| !text.is_empty());
                if changes_selection && this.abandon_clipboard() { this.refresh_chrome(cx); }
                if let Some(host) = this.input_host() {
                    if !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.arm_files(window);
                    }
                    if let Some(code) = super::surface::logical_key(&event.keystroke.key) {
                        host.send_key_event(Some(&cef::KeyEvent {
                            type_: cef::KeyEventType::RAWKEYDOWN,
                            windows_key_code: code,
                            modifiers: key_modifiers(&event.keystroke.modifiers),
                            ..Default::default()
                        }));
                    }
                    if !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.platform
                        && !event.keystroke.modifiers.alt
                    {
                        if let Some(text) = &event.keystroke.key_char {
                            super::bridge::text(&host, text);
                            // Prevent GPUI's fallback text insertion from also committing it.
                            cx.stop_propagation();
                        }
                    }
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                this.remote_key(&event.keystroke, false);
                if !this.options.remote && event.keystroke.key == "tab"
                    && accessibility::is_page_tab(&event.keystroke.modifiers) { return; }
                if let (Some(host), Some(code)) = (
                    this.input_host(),
                    super::surface::logical_key(&event.keystroke.key),
                ) {
                    host.send_key_event(Some(&cef::KeyEvent {
                        type_: cef::KeyEventType::KEYUP,
                        windows_key_code: code,
                        modifiers: key_modifiers(&event.keystroke.modifiers),
                        ..Default::default()
                    }));
                }
            }))
            .child(
                canvas(
                    move |bounds, window, _| {
                        pre.borrow_mut().bounds = bounds;
                        if let Ok(mut geometry) = shared.geometry.lock() {
                            *geometry = Geometry {
                                width: f32::from(bounds.size.width)
                                    .round()
                                    .clamp(1., 4096. / window.scale_factor().max(1.))
                                    as i32,
                                height: f32::from(bounds.size.height)
                                    .round()
                                    .clamp(1., 4096. / window.scale_factor().max(1.))
                                    as i32,
                                scale: window.scale_factor(),
                            };
                        }
                        local.then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal))
                    },
                    move |bounds, hitbox, window, cx| {
                        if let Some(hitbox) = hitbox {
                            let _ = owner.update(cx, |this, cx| this.paint_local_input(hitbox, window, cx));
                        }
                        for (id, target) in actions.borrow_mut().drain(..) {
                            let owner = owner.clone();
                            window.on_a11y_action(id, target.action, move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| this.accessibility_action(target, window, cx));
                            });
                        }
                        if !blocked && let Some(image) = &paint.borrow().image {
                            let started = super::perf::start();
                            let result = window.paint_image(
                                bounds,
                                bounds,
                                Corners::default(),
                                image.clone(),
                                0,
                                false,
                            );
                            if let Some(started) = started {
                                super::perf::record(started, "gpui_paint", format_args!(
                                    "image={:?} ok={}", image.id, u8::from(result.is_ok()),
                                ));
                            }
                        }
                    },
                )
                .size_full(),
            );
        content.into_any_element()
    }
}
impl Render for BrowserPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus).key_context("Browser").size_full().overflow_hidden().flex().flex_col()
            .when_some(self.agent_bar(cx), |el, bar| el.child(bar))
            .when_some(self.file_bar(cx), |el, bar| el.child(bar))
            .when_some(self.chrome.clone(), |el, root| el.child(div().flex_1().min_h_0().child(root)))
            .when_some(self.render_devtools(cx), |el, tools| el.child(tools))

    }
}

impl Focusable for BrowserPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Drop for BrowserPane {
    fn drop(&mut self) {
        self.begin_close();
        // Explicit close/on_release_in evict the image when a window exists;
        // window teardown handles the atlas if the window is already gone.
    }
}

// Chromium cef_event_flags_t values; logical keys only, not physical scan codes.
fn key_modifiers(modifiers: &Modifiers) -> u32 {
    u32::from(modifiers.shift) * 2
        | u32::from(modifiers.control) * 4
        | u32::from(modifiers.alt) * 8
        | u32::from(modifiers.platform) * 128
}

// Pinned Blink editing_behavior.cc's Linux OSR bindings, exact modifiers.
// Plaintext transport makes PasteAndMatchStyle equivalent to coordinated Paste.
fn clipboard_shortcut(key: &str, modifiers: &Modifiers) -> Option<&'static str> {
    if modifiers.alt || modifiers.platform { return None; }
    let key = key.to_ascii_lowercase();
    if modifiers.control && !modifiers.shift {
        match key.as_str() { "c" | "insert" => Some("copy"), "x" => Some("cut"), "v" => Some("paste"), _ => None }
    } else if modifiers.control && modifiers.shift && key == "v" {
        Some("paste")
    } else if !modifiers.control && modifiers.shift {
        match key.as_str() { "insert" => Some("paste"), "delete" => Some("cut"), _ => None }
    } else { None }
}
fn pointer_modifiers(modifiers: &Modifiers, pressed: Option<MouseButton>) -> u32 {
    use cef::sys::cef_event_flags_t as Flags;
    key_modifiers(modifiers) | match pressed {
        Some(MouseButton::Left) => Flags::EVENTFLAG_LEFT_MOUSE_BUTTON.0,
        Some(MouseButton::Middle) => Flags::EVENTFLAG_MIDDLE_MOUSE_BUTTON.0,
        Some(MouseButton::Right) => Flags::EVENTFLAG_RIGHT_MOUSE_BUTTON.0,
        _ => 0,
    }
}
// ClipboardItem::text() conflates an empty String entry with absent text and
// can coerce file paths. This bridge promises only actual plaintext entries.
fn clipboard_plaintext(item: gpui::ClipboardItem) -> Option<String> {
    let mut text = None;
    for entry in item.into_entries() {
        if let gpui::ClipboardEntry::String(value) = entry {
            text.get_or_insert_with(String::new).push_str(value.text());
        }
    }
    text
}

fn clipboard_failure(error: super::clipboard_shuttle::Failure) -> String {
    use super::clipboard_shuttle::Failure;
    match error {
        Failure::Busy => "Another page clipboard operation is still pending".into(),
        Failure::NotReady => "Page clipboard is initializing; retry shortly".into(),
        Failure::NoPlaintext => "Clipboard has no supported plain text".into(),
        Failure::PayloadTooLarge => "Page clipboard text exceeds 64 KiB".into(),
        Failure::OwnerChanged | Failure::Cancelled => "Page clipboard owner changed".into(),
        Failure::RestartRequired => "Page clipboard transport failed; restart the app to recover".into(),
        _ => format!("Page clipboard transport failed: {error:?}"),
    }
}
impl BrowserPane {
    fn reconcile_editing_generation(&mut self) {
        let current = self.shared.editing_generation.load(Ordering::Acquire);
        if current != self.editing_generation {
            self.invalidate_editing();
        }
    }
    fn abandon_clipboard(&mut self) -> bool {
        if let Some(pending) = self.clipboard.take() {
            super::cancel_clipboard(pending.id);
            self.clipboard_outcome = "cancelled";
            true
        } else { false }
    }
    fn invalidate_editing(&mut self) {
        self.cancel_local_gesture();
        self.abandon_clipboard();
        self.clipboard_error = None;
        self.page_context = None;
        self.address_context = None;
        self.shared.invalidate_editing();
        self.editing_generation = self.shared.editing_generation.load(Ordering::Acquire);
    }
    fn dismiss_context(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut menu) = self.shared.page_context.lock() { menu.take(); }
        let page = self.page_context.take().is_some();
        let address = self.address_context.take().is_some();
        if page || address { self.refresh_chrome(cx); }
    }
    fn focused_frame(&self) -> Option<(cef::Frame, super::context_menu::Identity)> {
        if self.closed || !self.visible || self.options.remote || self.shared.closed.load(Ordering::Acquire)
            || self.shared.certificate_blocked() { return None; }
        let browser = self.browser.as_ref()?;
        let frame = browser.focused_frame()?;
        if frame.is_valid() != 1 { return None; }
        let identity = super::context_menu::identity(browser, &frame);
        Some((frame, identity))
    }
    /// Public page-level seam for both commands and native editing shortcuts.
    /// Address editing uses the existing GPUI input actions, not page IPC.
    pub fn edit(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        self.reconcile_editing_generation();
        if self.closed || !self.visible || self.options.remote || !self.focus.contains_focused(window, cx) {
            return Err("Clipboard target is no longer focused".into());
        }
        if !self.page_focus.is_focused(window) {
            self.abandon_clipboard();
            let focus = window.focused(cx).ok_or("Address editor lost focus")?;
            // Dispatch synchronously to this exact editor, never a later focus owner.
            match command {
                "copy" => focus.dispatch_action(&gpui_base::input::Copy, window, cx),
                "cut" => focus.dispatch_action(&gpui_base::input::Cut, window, cx),
                "paste" => focus.dispatch_action(&gpui_base::input::Paste, window, cx),
                _ => return Err("Unknown clipboard action".into()),
            }
            return Ok(());
        }
        self.dismiss_context(cx);
        let operation = match command {
            "copy" => super::clipboard_shuttle::Operation::Copy,
            "cut" => super::clipboard_shuttle::Operation::Cut,
            "paste" => super::clipboard_shuttle::Operation::Paste,
            _ => return Err("Unknown clipboard action".into()),
        };
        let (_, frame) = self.focused_frame().ok_or("Page clipboard owner unavailable")?;
        let owner = super::clipboard_shuttle::OwnerStamp {
            owner: frame.browser as u64,
            document_generation: self.shared.editing_generation.load(Ordering::Acquire),
        };
        let text = if operation == super::clipboard_shuttle::Operation::Paste {
            cx.read_from_clipboard().and_then(clipboard_plaintext)
        } else { None };
        let browser = self.browser.as_ref().ok_or("Page clipboard owner closed")?;
        let id = super::begin_clipboard(owner, browser, operation, text).map_err(clipboard_failure)?;
        self.clipboard = Some(ClipboardOperation { id, owner, operation, frame });
        self.clipboard_outcome = "pending";
        self.clipboard_error = None;
        self.refresh_chrome(cx);
        cx.notify();
        Ok(())
    }
    fn clipboard_owner_is_current(&self, pending: &ClipboardOperation, window: &Window, cx: &App) -> bool {
        !self.closed && self.visible && !self.options.remote
            && self.page_focus.is_focused(window) && self.focus.contains_focused(window, cx)
            && self.shared.editing_generation.load(Ordering::Acquire) == pending.owner.document_generation
            && self.focused_frame().is_some_and(|(_, owner)| owner == pending.frame)
    }
    fn drain_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = super::clipboard_available();
        let busy = super::clipboard_busy();
        if ready != self.clipboard_ready || busy != self.clipboard_busy {
            self.clipboard_ready = ready;
            self.clipboard_busy = busy;
            self.refresh_chrome(cx);
        }
        let Some(pending) = self.clipboard.as_ref() else { return; };
        if !self.clipboard_owner_is_current(pending, window, cx) {
            let pending = self.clipboard.take().unwrap();
            super::cancel_clipboard(pending.id);
            self.clipboard_outcome = "cancelled";
            self.refresh_chrome(cx);
            return;
        }
        let id = pending.id;
        let owner = pending.owner;
        let operation = pending.operation;
        if matches!(super::clipboard_status(), Some(super::clipboard_shuttle::Status::ReadyForSource(ref request)) if request.transaction == id) {
            if let Some(browser) = &self.browser {
                if let Err(error) = super::dispatch_clipboard(id, owner, browser) {
                    self.clipboard_error = Some(clipboard_failure(error));
                } else if operation == super::clipboard_shuttle::Operation::Paste {
                    // Dispatch is observable while the actor retains the buffer
                    // until its native input-processing acknowledgment.
                    self.clipboard_outcome = "paste-dispatched";
                }
                self.refresh_chrome(cx);
            }
        }
        let Some(completion) = super::take_clipboard(id) else { return; };
        let pending = self.clipboard.take().unwrap();
        if completion.owner != pending.owner || completion.operation != pending.operation
            || completion.source.browser_id != pending.frame.browser
            || completion.source.frame_id != pending.frame.frame
            || !self.clipboard_owner_is_current(&pending, window, cx) {
            self.clipboard_outcome = "cancelled";
        } else {
            use super::clipboard_shuttle::{CompletionResult, Operation};
            self.clipboard_error = None;
            match completion.result {
                CompletionResult::CopiedText(text) => {
                    // The only page-to-OS side effect; no stale owner can reach it.
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.clipboard_outcome = "copied";
                }
                CompletionResult::NoUpdateObserved => {
                    self.clipboard_outcome = "no-update-observed";
                    self.clipboard_error = Some(if pending.operation == Operation::Cut {
                        "No page clipboard update observed; if Cut removed text, use Undo in the original editor".into()
                    } else { "No page clipboard update observed".into() });
                }
                CompletionResult::PasteDispatched => self.clipboard_outcome = "paste-dispatched",
                CompletionResult::Failed(error) => {
                    self.clipboard_outcome = "failed";
                    let mut message = clipboard_failure(error);
                    if pending.operation == Operation::Cut { message.push_str("; if Cut removed text, use Undo in the original editor"); }
                    self.clipboard_error = Some(message);
                }
            }
        }
        self.refresh_chrome(cx);
        cx.notify();
    }
    /// The tab owner may consume a link capability and open the returned URL in
    /// a real browser tab. Never implement this with a Herdr workspace tab.
    pub fn take_context_link(&mut self, token: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<String, String> {
        self.reconcile_editing_generation();
        if !self.can_open_link_in_tab || !self.page_focus.is_focused(window) { return Err("Browser tab capability unavailable".into()); }
        let (_, owner) = self.focused_frame().ok_or("Page menu owner closed")?;
        let menu = super::context_menu::PageContext::take(&mut self.page_context, token, &owner, self.editing_generation);
        self.refresh_chrome(cx);
        let menu = menu?;
        if !super::policy::allowed_navigation(&menu.link) { return Err("Link navigation unavailable".into()); }
        Ok(menu.link)
    }
    /// Acquire an address-menu capability for the current native browser and
    /// exact GPUI editor focus. Queued chrome callbacks include the owner they
    /// were rendered for, so they cannot open a menu for a replacement tab.
    pub fn address_context(&mut self, owner: &str, selection: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        self.reconcile_editing_generation();
        if !self.visible || self.closed || self.options.remote || self.page_focus.is_focused(window) || !self.focus.contains_focused(window, cx) {
            return Err("Address editor is no longer focused".into());
        }
        let (_, identity) = self.focused_frame().ok_or("Address owner unavailable")?;
        if identity.browser.to_string() != owner { return Err("Address owner changed".into()); }
        let focus = window.focused(cx).ok_or("Address editor lost focus")?;
        self.page_context = None;
        let token = super::context_menu::next_token();
        self.address_context = Some(AddressContext { token, owner: identity, focus, selection });
        self.refresh_chrome(cx);
        Ok(())
    }
    /// Consume the one-shot page-menu capability. The pane name in a command
    /// is only a lookup key: actual ownership is the native browser + frame.
    pub fn context_action(&mut self, token: &str, action: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        self.reconcile_editing_generation();
        if let Some(menu) = self.address_context.take() {
            self.refresh_chrome(cx);
            if menu.token.to_string() != token || !menu.focus.is_focused(window) || self.focused_frame().is_none_or(|(_, owner)| owner != menu.owner) {
                return Err("Stale address menu".into());
            }
            match action {
                "copy" | "cut" | "paste" => self.edit(action, window, cx)?,
                "select_all" => menu.focus.dispatch_action(&gpui_base::input::SelectAll, window, cx),
                "dismiss" => {},
                _ => return Err("Address action unavailable".into()),
            }
            return Ok(());
        }
        if !self.page_focus.is_focused(window) { self.invalidate_editing(); return Err("Page menu owner lost focus".into()); }
        let (frame, current) = self.focused_frame().ok_or("Page menu owner closed")?;
        let menu = super::context_menu::PageContext::take(&mut self.page_context, token, &current, self.editing_generation);
        self.refresh_chrome(cx);
        let menu = menu?;
        match action {
            "dismiss" => {},
            "copy_link" if !menu.link.is_empty() => {
                self.abandon_clipboard();
                cx.write_to_clipboard(ClipboardItem::new_string(menu.link));
                self.clipboard_outcome = "link-copied";
                self.clipboard_error = None;
                self.refresh_chrome(cx);
            }
            "open_link" if super::policy::allowed_navigation(&menu.link) => self.navigate(menu.link, window, cx),
            "copy" if menu.can_copy => { self.edit("copy", window, cx)?; },
            "cut" if menu.can_cut && menu.editable => { self.edit("cut", window, cx)?; },
            "paste" if menu.can_paste && menu.editable => { self.edit("paste", window, cx)?; },
            "back" => self.back(window, cx),
            "forward" => self.forward(window, cx),
            "reload" => self.reload(window, cx),
            "select_all" => frame.select_all(),
            _ => return Err("Page action unavailable".into()),
        }
        Ok(())
    }
    fn drain_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconcile_editing_generation();
        let active = self.visible && self.page_focus.is_focused(window);
        self.shared.editing_active.store(active, Ordering::Release);
        if !active && self.visible && self.address_context.as_ref().is_some_and(|menu| menu.focus.is_focused(window) && self.focused_frame().is_some_and(|(_, owner)| owner == menu.owner)) {
            return;
        }
        if !active {
            let had_menu = self.page_context.is_some() || self.address_context.is_some();
            if had_menu { self.invalidate_editing(); self.refresh_chrome(cx); }
            return;
        }
        let Some((_, owner)) = self.focused_frame() else { self.invalidate_editing(); return; };
        let menu = self.shared.page_context.lock().ok().and_then(|mut menu| menu.take());
        if let Some(menu) = menu {
            if menu.owner == owner && menu.generation == self.editing_generation {
                self.page_context = Some(menu);
                self.refresh_chrome(cx);
            }
        }
        if self.page_context.as_ref().is_some_and(|menu| menu.owner != owner) {
            self.dismiss_context(cx);
        }

    }
}

#[cfg(test)]
mod menu_owner_tests {
    use super::{BrowserPane, BrowserOptions};
    use gpui::{prelude::*, Context, Window, TestAppContext, div};
    use herdr_shell::ShellRuntime;
    use std::{path::PathBuf, sync::{Arc, atomic::Ordering}};
    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement { div() }
    }
    #[test]
    fn plaintext_snapshot_retains_empty_strings_without_coercing_files() {
        assert_eq!(super::clipboard_plaintext(gpui::ClipboardItem::new_string(String::new())), Some(String::new()));
        assert_eq!(super::clipboard_plaintext(gpui::ClipboardItem::new_string("λ 🦀\n ".into())), Some("λ 🦀\n ".into()));
        let files = gpui::ClipboardItem::from(gpui::ClipboardEntry::ExternalPaths(
            gpui::ExternalPaths(vec![std::path::PathBuf::from("/owned/not-plaintext")].into())));
        assert_eq!(super::clipboard_plaintext(files), None);
    }
    #[test]
    fn only_pinned_linux_native_clipboard_chords_are_coordinated() {
        for bits in 0..16 {
            let modifiers = gpui::Modifiers { control: bits & 1 != 0, shift: bits & 2 != 0,
                alt: bits & 4 != 0, platform: bits & 8 != 0, ..Default::default() };
            for key in ["c", "x", "v", "insert", "delete"] {
                let expected = match (key, bits) {
                    ("c", 1) | ("insert", 1) => Some("copy"),
                    ("x", 1) | ("delete", 2) => Some("cut"),
                    ("v", 1 | 3) | ("insert", 2) => Some("paste"),
                    _ => None,
                };
                assert_eq!(super::clipboard_shortcut(key, &modifiers), expected, "{key} modifiers {bits}");
            }
        }
    }
    #[test]
    fn pointer_modifiers_keep_pressed_button_and_keyboard_state() {
        let modifiers = gpui::Modifiers { shift: true, control: true, ..Default::default() };
        assert_eq!(super::pointer_modifiers(&modifiers, Some(gpui::MouseButton::Left)), 22);
        assert_eq!(super::pointer_modifiers(&modifiers, Some(gpui::MouseButton::Right)), 70);
        assert_eq!(super::pointer_modifiers(&modifiers, Some(gpui::MouseButton::Middle)), 38);
        assert_eq!(super::pointer_modifiers(&modifiers, None), 6);
    }
    fn menu(generation: u64) -> super::super::context_menu::PageContext {
        super::super::context_menu::PageContext {
            owner: super::super::context_menu::Identity { browser: 7, frame: "frame-a".into() },
            generation, token: super::super::context_menu::next_token(), link: "https://safe.test".into(),
            selection: String::new(), editable: false, can_copy: false, can_cut: false, can_paste: false,
        }
    }
    #[gpui::test]
    fn pane_revokes_menu_before_tab_swap_and_on_hide_navigation_chrome_change_and_close(cx: &mut TestAppContext) {
        cx.update(herdr_shell::init);
        let runtime = ShellRuntime::new_isolated_with_components(crate::browser_chrome::components()).unwrap();
        let window = cx.add_window(|_, _| Empty);
        window.update(cx, |_, window, cx| {
            let view = cx.new(|cx| BrowserPane::new(BrowserOptions {
                pane: "menu-owner-test".into(), workspace: "fixture".into(), url: "https://a.test".into(),
                tabs: Default::default(), profile_root: PathBuf::new(), remote: true, remote_machine: None, remote_core: None,
            }, runtime, window, cx));
            view.update(cx, |view, cx| {
                let old = view.shared.clone();
                view.page_context = Some(menu(view.editing_generation));
                *old.page_context.lock().unwrap() = view.page_context.clone();
                let mut tabs = view.tabs.clone();
                tabs.insert("b".into(), "https://b.test".into());
                view.sync_tabs(tabs, "https://b.test", window, cx);
                assert!(!Arc::ptr_eq(&old, &view.shared));
                assert!(old.page_context.lock().unwrap().is_none());
                assert!(old.editing_generation.load(Ordering::Acquire) > 0);
                assert!(crate::browser_chrome::state("menu-owner-test")["context"].is_null());
                assert_eq!(crate::browser_chrome::state("menu-owner-test")["can_open_link_in_tab"], true);
                assert_eq!(crate::browser_chrome::state("menu-owner-test")["clipboard_available"], false);
                view.options.remote = false; // Never yield to the native creation timer.
                for action in 0..6 {
                    view.set_visible(true, window, cx);
                    view.page_context = Some(menu(view.editing_generation));
                    *view.shared.page_context.lock().unwrap() = view.page_context.clone();
                    let before = view.shared.editing_generation.load(Ordering::Acquire);
                    match action {
                        0 => view.set_visible(false, window, cx),
                        1 => {
                            *view.shared.navigated.lock().unwrap() = Some("https://b.test".into());
                            view.navigate("https://changed.test".into(), window, cx);
                            assert!(view.shared.navigated.lock().unwrap().is_none());
                            assert!(!view.owns_navigation("b", "https://b.test"));
                            assert!(view.owns_navigation("b", &view.current_url()));
                        }
                        2 => view.set_chrome(None, 42, cx),
                        3 => view.focus_address(window, cx),
                        4 => {
                            view.publish_chrome();
                            let fresh = ShellRuntime::new_isolated_with_components(crate::browser_chrome::components()).unwrap();
                            view.replace_chrome_runtime(fresh);
                        }
                        _ => view.close(window, cx),
                    }
                    assert!(view.shared.page_context.lock().unwrap().is_none());
                    assert!(view.shared.editing_generation.load(Ordering::Acquire) > before);
                    assert!(crate::browser_chrome::state("menu-owner-test")["context"].is_null());
                }
            });
        }).unwrap();
        cx.run_until_parked();
    }
}
