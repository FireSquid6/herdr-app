use super::{
    accessibility::{Target, Tree},
    frames::Frames,
    keys::{self, Press},
    outbox::Outbox,
};
use browser_surface::{
    Handle, ToHelper, ToRenderer, VERSION,
    channel::Channel,
    memory::Reader,
    message::{Button, Geometry, MAX_TEXT, MAX_TREE, Point as At, Rectangle, flags, pieces},
};
use gpui::{accesskit::NodeId, *};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet}, ops::Range, rc::Rc, sync::Arc, time::Duration};

const UNSEEN: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_millis(250);
const RETRIES: u32 = 3;
const LINE: Pixels = px(18.);
const BUTTONS: [(MouseButton, Button, u32); 3] = [
    (MouseButton::Left, Button::Left, flags::LEFT_BUTTON),
    (MouseButton::Middle, Button::Middle, flags::MIDDLE_BUTTON),
    (MouseButton::Right, Button::Right, flags::RIGHT_BUTTON),
];

thread_local! {
    static ASKED: RefCell<HashMap<String, f64>> = RefCell::default();
}

#[derive(Clone, PartialEq)]
pub struct Binding {
    pub handle: Handle,
    pub pane: String,
    pub generation: u64,
}

pub struct Wishes {
    pub keyboard: f64,
    pub covered: bool,
}

enum News {
    Frame,
    Cursor(String),
    Caret(Vec<Rectangle>),
    Selection(Range<usize>),
    Tree(Option<Tree>),
}

struct Link {
    channel: Arc<Channel>,
    outbox: Arc<Outbox>,
    frames: Arc<Frames>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.outbox.close();
        self.channel.close();
    }
}

#[derive(Default)]
struct Pointer {
    pressed: [i32; BUTTONS.len()],
    last: Option<(Point<Pixels>, Modifiers)>,
    inside: bool,
    wheel: Point<f32>,
}

impl Pointer {
    fn captured(&self) -> bool {
        self.pressed.iter().any(|clicks| *clicks != 0)
    }

    fn flags(&self, modifiers: &Modifiers) -> u32 {
        BUTTONS.iter().zip(self.pressed).filter(|(_, clicks)| *clicks != 0).fold(keys::modifiers(modifiers), |all, ((_, _, flag), _)| all | flag)
    }
}

pub struct Surface {
    binding: Binding,
    focus: FocusHandle,
    link: Option<Link>,
    lost: bool,
    retries: u32,
    geometry: Option<Geometry>,
    number: u64,
    origin: Point<Pixels>,
    focused: bool,
    assisted: bool,
    pointer: Pointer,
    modifiers: Modifiers,
    down: HashSet<i32>,
    cursor: CursorStyle,
    caret: Vec<Rectangle>,
    selection: Range<usize>,
    marked: Option<(usize, Range<usize>)>,
    tree: Option<Rc<Tree>>,
    painted: bool,
    watching: bool,
}

fn converse(channel: &Channel, frames: &Frames, news: &async_channel::Sender<News>) -> Result<(), Box<dyn std::error::Error>> {
    let mut buffer = Vec::new();
    match channel.receive(&mut buffer)? {
        Some((ToRenderer::Welcome { version: VERSION }, None)) => {}
        _ => return Err("the browser refused this view".into()),
    }
    let mut tree = String::new();
    let mut parts = 0;
    while let Some((message, memory)) = channel.receive(&mut buffer)? {
        match (message, memory) {
            (ToRenderer::Buffers { surface, layout, scale }, Some(memory)) => {
                if !frames.use_buffers(surface, scale, Reader::open(&memory, layout)?) {
                    return Err("the browser went back to an older size".into());
                }
            }
            (ToRenderer::Frame { surface, sequence, slot, damage, painted }, None) => {
                if frames.arrive(surface, sequence, slot, damage, painted)? {
                    news.send_blocking(News::Frame)?;
                }
            }
            (ToRenderer::Cursor { cursor }, None) => news.send_blocking(News::Cursor(cursor))?,
            (ToRenderer::Caret { rects }, None) => news.send_blocking(News::Caret(rects))?,
            (ToRenderer::Selection { start, end }, None) => news.send_blocking(News::Selection(start as usize..(end.max(start)) as usize))?,
            (ToRenderer::Tree { part, parts: total, text }, None) => {
                if part == 0 {
                    tree.clear();
                    parts = total;
                }
                if total != parts || part >= total || tree.len() + text.len() > MAX_TREE {
                    return Err("the page description was malformed".into());
                }
                tree.push_str(&text);
                if part + 1 == total {
                    news.send_blocking(News::Tree(serde_json::from_str(&tree).ok().as_ref().and_then(Tree::parse)))?;
                }
            }
            _ => return Err("the browser sent something unexpected".into()),
        }
    }
    Ok(())
}

fn start(binding: &Binding, surface: u64, geometry: Geometry) -> std::io::Result<(Link, async_channel::Receiver<News>)> {
    let path = binding.handle.socket().ok_or_else(|| std::io::Error::other("there is no runtime directory"))?;
    let channel = Arc::new(Channel::connect(&path)?);
    let outbox = Arc::new(Outbox::default());
    let frames = Arc::new(Frames::new(outbox.clone()));
    outbox.push(ToHelper::Hello {
        version: VERSION,
        handle: binding.handle.as_str().to_owned(),
        pane: binding.pane.clone(),
        generation: binding.generation,
        surface,
        geometry,
    });
    let (news, heard) = async_channel::unbounded();
    std::thread::Builder::new().name("browser-input".into()).spawn({
        let (channel, outbox) = (channel.clone(), outbox.clone());
        move || {
            while let Some(message) = outbox.next() {
                if channel.send(&message, None).is_err() {
                    break;
                }
            }
            outbox.close();
            channel.close();
        }
    })?;
    std::thread::Builder::new().name("browser-frames".into()).spawn({
        let (channel, outbox, frames) = (channel.clone(), outbox.clone(), frames.clone());
        move || {
            if let Err(error) = converse(&channel, &frames, &news) {
                tracing::warn!("browser surface: {error}");
            }
            outbox.close();
            channel.close();
        }
    })?;
    Ok((Link { channel, outbox, frames }, heard))
}

fn cursor_style(name: &str) -> CursorStyle {
    match name {
        "pointer" => CursorStyle::PointingHand,
        "text" => CursorStyle::IBeam,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "crosshair" => CursorStyle::Crosshair,
        "grab" | "move" => CursorStyle::OpenHand,
        "grabbing" => CursorStyle::ClosedHand,
        "copy" => CursorStyle::DragCopy,
        "alias" => CursorStyle::DragLink,
        "context-menu" => CursorStyle::ContextualMenu,
        "not-allowed" | "no-drop" => CursorStyle::OperationNotAllowed,
        "col-resize" => CursorStyle::ResizeColumn,
        "row-resize" => CursorStyle::ResizeRow,
        "ew-resize" => CursorStyle::ResizeLeftRight,
        "ns-resize" => CursorStyle::ResizeUpDown,
        "nesw-resize" => CursorStyle::ResizeUpRightDownLeft,
        "nwse-resize" => CursorStyle::ResizeUpLeftDownRight,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "e-resize" => CursorStyle::ResizeRight,
        "w-resize" => CursorStyle::ResizeLeft,
        _ => CursorStyle::Arrow,
    }
}

impl Surface {
    pub fn new(binding: Binding, cx: &mut Context<Self>) -> Self {
        Self {
            binding,
            focus: cx.focus_handle(),
            link: None,
            lost: false,
            retries: 0,
            geometry: None,
            number: 0,
            origin: Point::default(),
            focused: false,
            assisted: false,
            pointer: Pointer::default(),
            modifiers: Modifiers::default(),
            down: HashSet::default(),
            cursor: CursorStyle::Arrow,
            caret: Vec::new(),
            selection: 0..0,
            marked: None,
            tree: None,
            painted: false,
            watching: false,
        }
    }

    fn take_keyboard(&self, pane: &str, asked: f64, window: &mut Window, cx: &mut Context<Self>) {
        let news = ASKED.with_borrow_mut(|before| {
            let last = before.entry(pane.to_owned()).or_default();
            let news = asked > *last;
            *last = last.max(asked);
            news
        });
        if news {
            self.focus.focus(window, cx);
        }
    }

    fn tell(&self, message: ToHelper) {
        if let Some(link) = &self.link {
            link.outbox.push(message);
        }
    }

    fn fit(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.origin = bounds.origin;
        let side = |length: Pixels| f32::from(length).ceil().clamp(1., 8192.) as u32;
        let geometry = Geometry { width: side(bounds.size.width), height: side(bounds.size.height), scale: window.scale_factor() };
        if geometry.pixels().is_none() || !geometry.valid() {
            return;
        }
        if self.geometry != Some(geometry) {
            self.geometry = Some(geometry);
            self.number += 1;
            self.tell(ToHelper::Size { surface: self.number, geometry });
        }
        if self.link.is_none() && !self.lost {
            self.connect(geometry, window, cx);
        }
    }

    fn connect(&mut self, geometry: Geometry, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = false;
        self.assisted = false;
        self.tree = None;
        self.marked = None;
        let heard = match start(&self.binding, self.number, geometry) {
            Ok((link, heard)) => {
                self.link = Some(link);
                heard
            }
            Err(error) => {
                tracing::warn!("browser surface: {error}");
                self.lost = true;
                return;
            }
        };
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(news) = heard.recv().await {
                if this.update_in(cx, |this, window, cx| this.hear(news, window, cx)).is_err() {
                    return;
                }
            }
            let Ok(again) = this.update(cx, |this, cx| {
                this.link = None;
                this.lost = true;
                this.retries += 1;
                cx.notify();
                this.retries <= RETRIES
            }) else {
                return;
            };
            if again {
                cx.background_executor().timer(RETRY).await;
                let _ = this.update(cx, |this, cx| {
                    this.lost = false;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn hear(&mut self, news: News, window: &mut Window, cx: &mut Context<Self>) {
        match news {
            News::Frame => {
                let Some(link) = &self.link else { return };
                let frames = link.frames.clone();
                if !self.painted {
                    cx.notify();
                }
                window.request_present();
                if !std::mem::replace(&mut self.watching, true) {
                    cx.spawn(async move |this, cx| {
                        loop {
                            let uploads = frames.uploads();
                            cx.background_executor().timer(UNSEEN).await;
                            if !frames.suspend_if_unseen(uploads) {
                                break;
                            }
                        }
                        let _ = this.update(cx, |this, _| this.watching = false);
                    })
                    .detach();
                }
            }
            News::Cursor(name) => {
                self.cursor = cursor_style(&name);
                cx.notify();
            }
            News::Caret(rects) => {
                self.caret = rects;
                window.invalidate_character_coordinates();
            }
            News::Selection(range) => self.selection = range,
            News::Tree(tree) => {
                self.tree = tree.map(Rc::new);
                cx.notify();
            }
        }
    }

    fn at(&self, position: Point<Pixels>, modifiers: &Modifiers) -> At {
        let place = position - self.origin;
        At { x: f32::from(place.x).floor() as i32, y: f32::from(place.y).floor() as i32, flags: self.pointer.flags(modifiers) }
    }

    fn follow_focus(&mut self, window: &Window) {
        let focused = self.link.is_some() && window.is_window_active() && self.focus.is_focused(window);
        if self.focused != focused {
            self.focused = focused;
            self.down.clear();
            self.pointer.pressed = Default::default();
            self.marked = None;
            self.modifiers = Modifiers::default();
            self.tell(ToHelper::Focus { focused });
        }
    }

    fn pointer_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = BUTTONS.iter().position(|(button, ..)| *button == event.button) else { return };
        self.focus.focus(window, cx);
        self.follow_focus(window);
        self.cancel_composition();
        let clicks = event.click_count.clamp(1, 3) as i32;
        self.pointer.pressed[index] = clicks;
        self.pointer.last = Some((event.position, event.modifiers));
        self.pointer.inside = true;
        let at = self.at(event.position, &event.modifiers);
        self.tell(ToHelper::Down { at, button: BUTTONS[index].1, clicks });
        window.prevent_default();
    }

    fn pointer_move(&mut self, position: Point<Pixels>, modifiers: Modifiers, inside: bool) -> bool {
        let captured = self.pointer.captured();
        if captured || inside || self.pointer.inside {
            let at = self.at(position, &modifiers);
            self.tell(ToHelper::Move { at, left: !inside });
        }
        self.pointer.last = Some((position, modifiers));
        self.pointer.inside = inside;
        captured
    }

    fn pointer_up(&mut self, event: &MouseUpEvent, inside: bool) -> bool {
        let Some(index) = BUTTONS.iter().position(|(button, ..)| *button == event.button) else { return false };
        let clicks = std::mem::take(&mut self.pointer.pressed[index]);
        if clicks == 0 {
            return false;
        }
        let at = self.at(event.position, &event.modifiers);
        self.tell(ToHelper::Up { at, button: BUTTONS[index].1, clicks });
        self.pointer_move(event.position, event.modifiers, inside);
        true
    }

    fn pointer_gone(&mut self) {
        if self.pointer.captured() {
            self.tell(ToHelper::CaptureLost);
        } else if self.pointer.inside
            && let Some((position, modifiers)) = self.pointer.last
        {
            self.pointer_move(position, modifiers, false);
        }
        self.pointer = Pointer::default();
    }

    fn wheel(&mut self, event: &ScrollEvent) {
        let delta = event.delta.pixel_delta(LINE);
        let whole = |left: &mut f32, more: Pixels| {
            *left += f32::from(more);
            let whole = left.trunc();
            *left -= whole;
            whole as i32
        };
        let dx = whole(&mut self.pointer.wheel.x, delta.x);
        let dy = whole(&mut self.pointer.wheel.y, delta.y);
        if dx != 0 || dy != 0 {
            let at = self.at(event.position, &event.modifiers);
            self.tell(ToHelper::Wheel { at, dx, dy });
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let character = match keys::press(keystroke) {
            Press::Mod => return,
            Press::Paste => {
                cx.stop_propagation();
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.insert(&text);
                }
                return;
            }
            Press::Text(text) => {
                cx.stop_propagation();
                return self.insert(&text);
            }
            Press::Key { character } => character,
        };
        cx.stop_propagation();
        let code = keys::code(&keystroke.key);
        let held = if event.is_held { flags::REPEAT } else { 0 };
        if code != 0 {
            self.down.insert(code);
        }
        self.tell(ToHelper::Key { down: true, code, character, flags: keys::modifiers(&keystroke.modifiers) | held });
    }

    fn key_up(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        let code = keys::code(&event.keystroke.key);
        if self.down.remove(&code) {
            cx.stop_propagation();
            self.tell(ToHelper::Key { down: false, code, character: 0, flags: keys::modifiers(&event.keystroke.modifiers) });
        }
    }

    fn modifiers_changed(&mut self, modifiers: Modifiers) {
        for (down, code) in keys::changed(&self.modifiers, &modifiers) {
            self.tell(ToHelper::Key { down, code, character: 0, flags: keys::modifiers(&modifiers) });
        }
        self.modifiers = modifiers;
        if self.pointer.captured()
            && let Some((position, _)) = self.pointer.last
        {
            self.pointer_move(position, modifiers, self.pointer.inside);
        }
    }

    fn insert(&mut self, text: &str) {
        self.marked = None;
        for piece in pieces(text, MAX_TEXT) {
            self.tell(ToHelper::Text { text: piece.to_owned() });
        }
    }

    fn cancel_composition(&mut self) {
        if self.marked.take().is_some() {
            self.tell(ToHelper::CancelCompose);
        }
    }

    fn assist(&mut self, active: bool) {
        if self.assisted != active && self.link.is_some() {
            self.assisted = active;
            self.tree = self.tree.take().filter(|_| active);
            self.tell(ToHelper::Accessibility { enabled: active });
        }
    }
}

impl EntityInputHandler for Surface {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.focused
    }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let range = self.marked.as_ref().map_or_else(|| self.selection.clone(), |(_, selected)| selected.clone());
        self.focused.then_some(UTF16Selection { range, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|(length, _)| 0..*length)
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.cancel_composition();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, _: &mut Context<Self>) {
        if !self.focused {
            return;
        }
        if text.is_empty() {
            if range.is_some() {
                self.cancel_composition();
            }
            return;
        }
        self.insert(text);
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) {
        if !self.focused || text.len() > MAX_TEXT {
            return;
        }
        if text.is_empty() {
            return self.cancel_composition();
        }
        let length = text.encode_utf16().count();
        let selected = selected.unwrap_or(length..length);
        let start = selected.start.min(length);
        let end = selected.end.clamp(start, length);
        self.marked = Some((length, start..end));
        self.tell(ToHelper::Compose { text: text.to_owned(), start: start as u32, end: end as u32 });
    }

    fn bounds_for_range(&mut self, range: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        self.marked.as_ref()?;
        let caret = self.caret.get(range.start).or_else(|| self.caret.last())?;
        let place = bounds.origin + point(px(caret.x as f32), px(caret.y as f32));
        Some(Bounds::new(place, size(px(caret.width.max(1) as f32), px(caret.height as f32))))
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, _: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.insert(&text);
        }
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

pub struct View {
    pub surface: Entity<Surface>,
    pub id: ElementId,
    pub actions: Vec<(NodeId, Target)>,
    pub tree: Option<Rc<Tree>>,
    pub covered: bool,
}

impl View {
    fn paint_pointer(&self, hitbox: &Hitbox, window: &mut Window) {
        let (surface, over) = (self.surface.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && over.is_hovered(window) {
                surface.update(cx, |surface, cx| surface.pointer_down(event, window, cx));
            }
        });
        let (surface, over) = (self.surface.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                let inside = over.is_hovered(window) && !cx.has_active_drag();
                if surface.update(cx, |surface, _| surface.pointer_move(event.position, event.modifiers, inside)) {
                    cx.stop_propagation();
                }
            }
        });
        let (surface, over) = (self.surface.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                let inside = over.is_hovered(window) && !cx.has_active_drag();
                if surface.update(cx, |surface, _| surface.pointer_up(event, inside)) {
                    cx.stop_propagation();
                }
            }
        });
        let surface = self.surface.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture {
                surface.update(cx, |surface, _| surface.pointer_gone());
            }
        });
        let (surface, over) = (self.surface.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && over.should_handle_scroll(window) {
                surface.update(cx, |surface, _| surface.wheel(event));
                cx.stop_propagation();
            }
        });
    }
}

impl Element for View {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::WebView)
    }

    fn a11y_synthetic_children(&mut self, _: &mut Hitbox, builder: &mut A11ySubtreeBuilder) {
        self.actions.clear();
        if let Some(tree) = &self.tree {
            tree.mount(builder, &mut self.actions);
        }
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let style = Style { size: size(relative(1.).into(), relative(1.).into()), ..Default::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        let assisted = window.is_a11y_active();
        self.surface.update(cx, |surface, cx| {
            window.set_focus_handle(&surface.focus, cx);
            surface.fit(bounds, window, cx);
            surface.follow_focus(window);
            surface.assist(assisted);
        });
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus, frames, cursor, scale) = {
            let surface = self.surface.read(cx);
            (surface.focus.clone(), surface.link.as_ref().map(|link| link.frames.clone()), surface.cursor, window.scale_factor())
        };
        let ready = frames.filter(|frames| !frames.is_empty() && frames.scale() == Some(scale));
        self.surface.update(cx, |surface, _| surface.painted = ready.is_some());
        if let Some(frames) = ready {
            window.paint_live_picture(bounds, frames);
        }
        if !self.covered {
            window.set_cursor_style(cursor, hitbox);
            self.paint_pointer(hitbox, window);
        }
        window.set_key_context(KeyContext::parse(super::CONTEXT).expect("a valid key context"));
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.surface.clone()), cx);
        let surface = self.surface.clone();
        window.on_key_event(move |event: &KeyDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                surface.update(cx, |surface, cx| surface.key_down(event, cx));
            }
        });
        let surface = self.surface.clone();
        window.on_key_event(move |event: &KeyUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                surface.update(cx, |surface, cx| surface.key_up(event, cx));
            }
        });
        let surface = self.surface.clone();
        window.on_modifiers_changed(move |event, _, cx| {
            surface.update(cx, |surface, _| surface.modifiers_changed(event.modifiers));
        });
        for (node, target) in self.actions.drain(..) {
            let surface = self.surface.clone();
            window.on_a11y_action(node, target.action, move |_, window, cx| {
                surface.update(cx, |surface, cx| {
                    if let Some(request) = surface.tree.as_ref().and_then(|tree| tree.request(target)) {
                        surface.focus.focus(window, cx);
                        surface.follow_focus(window);
                        surface.tell(request);
                    }
                });
            });
        }
    }
}

pub fn view(id: &str, binding: Binding, wishes: Wishes, window: &mut Window, cx: &mut App) -> AnyElement {
    let key = SharedString::from(format!("{id}-{}", binding.handle.as_str()));
    let surface = window.use_keyed_state(key, cx, |_, cx| Surface::new(binding.clone(), cx));
    surface.update(cx, |surface, cx| {
        surface.take_keyboard(&binding.pane, wishes.keyboard, window, cx);
        if wishes.covered {
            surface.pointer_gone();
        }
    });
    let (lost, tree) = {
        let surface = surface.read(cx);
        (surface.lost && surface.retries > RETRIES, surface.tree.clone())
    };
    div()
        .relative()
        .size_full()
        .bg(white())
        .child(View { surface, id: ElementId::Name("page".into()), actions: Vec::new(), tree, covered: wishes.covered })
        .children(lost.then(|| {
            div().absolute().inset_0().flex().items_center().justify_center().text_color(black()).child("This view lost the browser. Reload the page to reconnect.")
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn focused(cx: &mut TestAppContext) -> (WindowHandle<Surface>, Arc<Outbox>, Channel) {
        let handle: Handle = "ab".repeat(32).parse().unwrap();
        let (channel, other) = Channel::pair().unwrap();
        let outbox = Arc::new(Outbox::default());
        let window = cx.add_window(|_, cx| {
            let mut surface = Surface::new(Binding { handle, pane: "one".into(), generation: 1 }, cx);
            surface.link = Some(Link { channel: Arc::new(channel), outbox: outbox.clone(), frames: Arc::new(Frames::new(outbox.clone())) });
            surface.focused = true;
            surface
        });
        outbox.drain();
        (window, outbox, other)
    }

    impl Render for Surface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn an_input_method_composes_commits_and_cancels(cx: &mut TestAppContext) {
        let (window, outbox, _other) = focused(cx);
        window
            .update(cx, |surface, window, cx| {
                surface.replace_and_mark_text_in_range(None, "に", None, window, cx);
                surface.replace_and_mark_text_in_range(None, "に😀", Some(1..9), window, cx);
                assert_eq!(surface.marked_text_range(window, cx), Some(0..3));
                assert_eq!(surface.selected_text_range(false, window, cx).unwrap().range, 1..3);
                surface.caret = vec![Rectangle { x: 5, y: 6, width: 0, height: 12 }];
                let bounds = Bounds::new(point(px(100.), px(200.)), size(px(300.), px(300.)));
                assert_eq!(surface.bounds_for_range(0..1, bounds, window, cx), Some(Bounds::new(point(px(105.), px(206.)), size(px(1.), px(12.)))));
                surface.replace_text_in_range(None, "日本", window, cx);
                assert_eq!(surface.marked_text_range(window, cx), None);
                surface.replace_and_mark_text_in_range(None, "x", None, window, cx);
                surface.replace_and_mark_text_in_range(None, "", None, window, cx);
                surface.unmark_text(window, cx);
            })
            .unwrap();
        let compose = |text: &str, start, end| ToHelper::Compose { text: text.into(), start, end };
        assert_eq!(
            outbox.drain(),
            [compose("に", 1, 1), compose("に😀", 1, 3), ToHelper::Text { text: "日本".into() }, compose("x", 1, 1), ToHelper::CancelCompose]
        );
    }

    #[gpui::test]
    fn an_unfocused_page_takes_no_text(cx: &mut TestAppContext) {
        let (window, outbox, _other) = focused(cx);
        window
            .update(cx, |surface, window, cx| {
                surface.focused = false;
                assert!(!surface.accepts_text_input(window, cx));
                surface.replace_text_in_range(None, "secret", window, cx);
                surface.replace_and_mark_text_in_range(None, "secret", None, window, cx);
            })
            .unwrap();
        assert_eq!(outbox.drain(), []);
    }
}
