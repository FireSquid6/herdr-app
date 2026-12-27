use crate::{accessibility, control, devtools, handlers, input, surfaces};
use browser_surface::{
    Damage, Layout, ToRenderer,
    channel::Channel,
    memory::Writer,
    message::{Geometry, Rectangle, ToHelper},
    slots::Slots,
};
use cef::{Browser, BrowserHost, ImplBrowser, ImplBrowserHost, JsdialogCallback, PaintElementType, Rect, Registration};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

const UNSHOWN: Geometry = Geometry { width: 1280, height: 720, scale: 1.0 };

struct Popup {
    area: Rect,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Default)]
struct View {
    channel: Option<Arc<Channel>>,
    surface: u64,
    drawn: Option<(u64, Writer, Slots)>,
    sequence: u64,
    waiting: bool,
    visible: bool,
    popup: Option<Popup>,
}

#[derive(Default, Clone, Copy)]
struct Counts {
    paints: u64,
    published: u64,
    held_back: u64,
}

pub struct Page {
    geometry: Mutex<Geometry>,
    view: Mutex<View>,
    counts: Mutex<Counts>,
    dialog: Mutex<Option<JsdialogCallback>>,
    pub input: Mutex<input::Pointer>,
}

struct Entry {
    page: Arc<Page>,
    browser: Browser,
    target: Option<String>,
    _observer: Option<Registration>,
}

type Created = Box<dyn FnOnce(Result<String, String>)>;

thread_local! {
    static PAGES: RefCell<HashMap<i32, Entry>> = RefCell::default();
    static STOPPING: Cell<bool> = const { Cell::new(false) };
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

impl Default for Page {
    fn default() -> Self {
        Self { geometry: Mutex::new(UNSHOWN), view: Mutex::default(), counts: Mutex::default(), dialog: Mutex::default(), input: Mutex::default() }
    }
}

impl Page {
    pub fn geometry(&self) -> Geometry {
        *locked(&self.geometry)
    }

    pub fn tell(&self, message: &ToRenderer) {
        let channel = locked(&self.view).channel.clone();
        if let Some(channel) = channel
            && channel.try_send(message, None).is_err_and(|error| error.kind() != std::io::ErrorKind::WouldBlock)
        {
            channel.close();
        }
    }

    pub fn hold_dialog(&self, callback: Option<JsdialogCallback>) {
        let before = std::mem::replace(&mut *locked(&self.dialog), callback);
        drop(before);
    }

    pub fn popup_shown(&self, shown: bool) -> bool {
        let mut view = locked(&self.view);
        if shown {
            return false;
        }
        let Some(popup) = view.popup.take() else { return false };
        let area = self.popup_damage(&popup, &view);
        if let (Some(area), Some((_, _, slots))) = (area, &mut view.drawn) {
            slots.note(area);
        }
        true
    }

    pub fn popup_moved(&self, area: &Rect) {
        let mut view = locked(&self.view);
        view.popup = Some(Popup { area: area.clone(), width: 0, height: 0, pixels: Vec::new() });
    }

    fn popup_damage(&self, popup: &Popup, view: &View) -> Option<Damage> {
        let scale = self.geometry().scale;
        let (_, writer, _) = view.drawn.as_ref()?;
        let at = |value: i32| (value as f32 * scale).round() as i32;
        writer.layout().clamp(at(popup.area.x), at(popup.area.y), popup.width as i32, popup.height as i32)
    }

    pub fn paint_popup(&self, pixels: &[u8], width: u32, height: u32) -> bool {
        let mut view = locked(&self.view);
        let Some(popup) = &mut view.popup else { return false };
        popup.width = width;
        popup.height = height;
        popup.pixels.clear();
        popup.pixels.extend_from_slice(pixels);
        true
    }

    pub fn paint(&self, damage: &[Rect], pixels: &[u8], width: u32, height: u32) {
        let painted = now();
        locked(&self.counts).paints += 1;
        let mut guard = locked(&self.view);
        let view = &mut *guard;
        let Some(channel) = view.channel.clone().filter(|_| view.visible) else { return };
        let Some(layout) = Layout::new(width, height) else { return };
        let geometry = self.geometry();
        let expected = geometry.pixels().unwrap_or_default();
        if width.abs_diff(expected.0) > 1 || height.abs_diff(expected.1) > 1 {
            return;
        }
        let current = view.drawn.as_ref().is_some_and(|(surface, writer, _)| *surface == view.surface && writer.layout() == layout);
        if !current {
            let Ok((writer, memory)) = Writer::create(layout) else { return };
            if channel.try_send(&ToRenderer::Buffers { surface: view.surface, layout, scale: geometry.scale }, Some(&memory)).is_err() {
                return channel.close();
            }
            view.drawn = Some((view.surface, writer, Slots::new(layout.slots, layout.whole())));
        }
        let popup = view.popup.take();
        let covered = popup.as_ref().and_then(|popup| self.popup_damage(popup, view));
        let Some((surface, writer, slots)) = &mut view.drawn else { return };
        for area in damage.iter().filter_map(|area| layout.clamp(area.x, area.y, area.width, area.height)).chain(covered) {
            slots.note(area);
        }
        match slots.lend() {
            Some((slot, missed)) => {
                writer.copy(slot, missed, pixels);
                if let (Some(popup), Some(area)) = (&popup, covered) {
                    writer.overlay(slot, area, &popup.pixels, popup.width);
                }
                view.sequence += 1;
                view.waiting = false;
                let frame = ToRenderer::Frame { surface: *surface, sequence: view.sequence, slot, damage: missed, painted };
                if channel.try_send(&frame, None).is_err() {
                    channel.close();
                }
                locked(&self.counts).published += 1;
            }
            None => {
                if slots.lent() == layout.slots as usize {
                    view.waiting = true;
                    locked(&self.counts).held_back += 1;
                }
            }
        }
        view.popup = popup;
    }

    fn released(&self, surface: u64, slot: u32) -> bool {
        let mut view = locked(&self.view);
        let returned = view.drawn.as_mut().is_some_and(|(current, _, slots)| *current == surface && slots.release(slot));
        returned && std::mem::take(&mut view.waiting)
    }
}

fn entry<T>(id: i32, read: impl FnOnce(&Entry) -> T) -> Option<T> {
    PAGES.with_borrow(|pages| pages.get(&id).map(read))
}

pub fn host_of(id: i32) -> Option<BrowserHost> {
    entry(id, |entry| entry.browser.clone()).and_then(|browser| browser.host())
}

pub fn find(target: &str) -> Option<i32> {
    PAGES.with_borrow(|pages| pages.iter().find(|(_, entry)| entry.target.as_deref() == Some(target)).map(|(id, _)| *id))
}

pub fn page(id: i32) -> Option<Arc<Page>> {
    entry(id, |entry| entry.page.clone())
}

pub fn created(page: Arc<Page>, browser: &Browser) {
    let id = browser.identifier();
    let observer = browser.host().and_then(|host| devtools::observe(&host));
    PAGES.with_borrow_mut(|pages| pages.insert(id, Entry { page, browser: browser.clone(), target: None, _observer: observer }));
    identify(id, None);
}

fn identify(id: i32, then: Option<Created>) {
    let known = entry(id, |entry| entry.target.clone()).flatten();
    if let (Some(target), true) = (known, then.is_some()) {
        return then.into_iter().for_each(|then| then(Ok(target.clone())));
    }
    let Some(host) = host_of(id) else {
        return then.into_iter().for_each(|then| then(Err("the tab closed".into())));
    };
    devtools::ask(&host, "Target.getTargetInfo", json!({}), move |answer| {
        let target = answer.and_then(|answer| answer["targetInfo"]["targetId"].as_str().map(str::to_owned).ok_or_else(|| "the tab has no name".to_owned()));
        if let Ok(target) = &target {
            PAGES.with_borrow_mut(|pages| {
                if let Some(entry) = pages.get_mut(&id) {
                    entry.target = Some(target.clone());
                }
            });
        }
        if let Some(then) = then {
            then(target);
        }
    });
}

pub fn create(url: &str, then: impl FnOnce(Result<String, String>) + 'static) {
    if STOPPING.get() {
        return then(Err("the browser is closing".into()));
    }
    if !handlers::navigable(url) {
        return then(Err("only http, https and about:blank addresses are allowed".into()));
    }
    let page = Arc::new(Page::default());
    match handlers::open(page, url) {
        Some(browser) => identify(browser.identifier(), Some(Box::new(then))),
        None => then(Err("the browser could not open a tab".into())),
    }
}

pub fn close(target: &str) -> Result<(), String> {
    let host = find(target).and_then(host_of).ok_or("no such tab")?;
    host.close_browser(1);
    Ok(())
}

pub fn closed(id: i32) {
    let entry = PAGES.with_borrow_mut(|pages| pages.remove(&id));
    if let Some(target) = entry.as_ref().and_then(|entry| entry.target.clone()) {
        surfaces::revoke_target(&target);
        control::say(&json!({ "event": "closed", "target": target }));
    }
    drop(entry);
    if STOPPING.get() && PAGES.with_borrow(HashMap::is_empty) {
        cef::quit_message_loop();
    }
}

pub fn crashed(id: i32) {
    if let Some(target) = entry(id, |entry| entry.target.clone()).flatten() {
        control::say(&json!({ "event": "crashed", "target": target }));
    }
}

pub fn stop() {
    if STOPPING.replace(true) {
        return;
    }
    surfaces::revoke_all();
    let browsers: Vec<Browser> = PAGES.with_borrow(|pages| pages.values().map(|entry| entry.browser.clone()).collect());
    if browsers.is_empty() {
        cef::quit_message_loop();
    }
    for host in browsers.iter().filter_map(ImplBrowser::host) {
        host.close_browser(1);
    }
}

pub fn forget_all() {
    PAGES.take();
}

pub fn stats() -> Value {
    PAGES.with_borrow(|pages| {
        pages
            .values()
            .map(|entry| {
                let counts = *locked(&entry.page.counts);
                json!({ "target": entry.target, "paints": counts.paints, "published": counts.published, "heldBack": counts.held_back })
            })
            .collect()
    })
}

pub fn repaint(id: i32) {
    if let Some(host) = host_of(id) {
        host.invalidate(PaintElementType::VIEW);
    }
}

pub fn attach(id: i32, channel: Arc<Channel>, surface: u64, geometry: Geometry) -> bool {
    let (Some(page), Some(host)) = (page(id), host_of(id)) else { return false };
    accessibility::watch(id, None);
    let before = {
        let mut view = locked(&page.view);
        view.surface = surface;
        view.drawn = None;
        view.waiting = false;
        view.visible = true;
        view.channel.replace(channel)
    };
    if let Some(before) = before {
        before.close();
    }
    resize(&page, &host, geometry);
    host.was_hidden(0);
    host.invalidate(PaintElementType::VIEW);
    true
}

pub fn detach(id: i32, channel: &Arc<Channel>) {
    let Some(page) = page(id) else { return };
    {
        let mut view = locked(&page.view);
        if !view.channel.as_ref().is_some_and(|current| Arc::ptr_eq(current, channel)) {
            return;
        }
        view.channel = None;
        view.drawn = None;
        view.visible = false;
    }
    accessibility::watch(id, None);
    if let Some(host) = host_of(id) {
        input::reset(&page, &host);
        host.set_focus(0);
        host.was_hidden(1);
    }
}

fn resize(page: &Page, host: &BrowserHost, geometry: Geometry) {
    let before = std::mem::replace(&mut *locked(&page.geometry), geometry);
    if before.scale != geometry.scale {
        host.notify_screen_info_changed();
    }
    host.was_resized();
}

pub fn receive(id: i32, message: ToHelper) {
    let (Some(page), Some(host)) = (page(id), host_of(id)) else { return };
    match message {
        ToHelper::Hello { .. } => {}
        ToHelper::Size { surface, geometry } => {
            locked(&page.view).surface = surface;
            resize(&page, &host, geometry);
            host.invalidate(PaintElementType::VIEW);
        }
        ToHelper::Visible { visible } => {
            if std::mem::replace(&mut locked(&page.view).visible, visible) == visible {
                return;
            }
            if !visible {
                input::reset(&page, &host);
            }
            host.was_hidden(i32::from(!visible));
            if visible {
                if let Some((_, writer, slots)) = &mut locked(&page.view).drawn {
                    slots.note(writer.layout().whole());
                }
                host.invalidate(PaintElementType::VIEW);
            }
        }
        ToHelper::Release { surface, slot } => {
            if page.released(surface, slot) {
                host.invalidate(PaintElementType::VIEW);
            }
        }
        ToHelper::Accessibility { enabled } => {
            let channel = locked(&page.view).channel.clone();
            accessibility::watch(id, channel.filter(|_| enabled));
        }
        ToHelper::Act { frame, node, action } => accessibility::act(id, frame, node, action),
        message => input::handle(&page, &host, message),
    }
}

pub fn rectangles(rects: &[Rect]) -> Vec<Rectangle> {
    rects.iter().take(512).map(|rect| Rectangle { x: rect.x, y: rect.y, width: rect.width, height: rect.height }).collect()
}
