use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Write as _;

const WARNING: &str = "This destroys all apps, private files and logs in this desktop.";

fn fit(bounds: Bounds<Pixels>, width: u16, height: u16) -> Bounds<Pixels> {
    let scale =
        (f32::from(bounds.size.width) / f32::from(width)).min(f32::from(bounds.size.height) / f32::from(height));
    let display = size(px(f32::from(width) * scale), px(f32::from(height) * scale));
    Bounds::new(
        bounds.origin
            + point(
                (bounds.size.width - display.width) / 2.,
                (bounds.size.height - display.height) / 2.,
            ),
        display,
    )
}

fn pixel(bounds: Bounds<Pixels>, position: Point<Pixels>, width: u16, height: u16) -> Option<(u16, u16)> {
    let x = f32::from(position.x - bounds.origin.x) / f32::from(bounds.size.width);
    let y = f32::from(position.y - bounds.origin.y) / f32::from(bounds.size.height);
    ((0. ..1.).contains(&x) && (0. ..1.).contains(&y))
        .then(|| ((x * f32::from(width)) as u16, (y * f32::from(height)) as u16))
}

fn keysym(key: &str) -> Option<String> {
    Some(match key {
        "enter" => "Return".into(),
        "escape" => "Escape".into(),
        "backspace" => "BackSpace".into(),
        "tab" => "Tab".into(),
        "space" | " " => "space".into(),
        "left" => "Left".into(),
        "right" => "Right".into(),
        "up" => "Up".into(),
        "down" => "Down".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "delete" => "Delete".into(),
        "insert" => "Insert".into(),
        "pageup" => "Page_Up".into(),
        "pagedown" => "Page_Down".into(),
        "-" | "_" => "minus".into(),
        "=" | "+" => "equal".into(),
        "[" | "{" => "bracketleft".into(),
        "]" | "}" => "bracketright".into(),
        ";" | ":" => "semicolon".into(),
        "'" | "\"" => "apostrophe".into(),
        "`" | "~" => "grave".into(),
        "\\" | "|" => "backslash".into(),
        "," | "<" => "comma".into(),
        "." | ">" => "period".into(),
        "/" | "?" => "slash".into(),
        key if key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=12).contains(&number)) =>
        {
            key.to_uppercase()
        }
        key if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() => key.to_ascii_lowercase(),
        _ => return None,
    })
}

fn button_name(button: MouseButton) -> Option<&'static str> {
    match button {
        MouseButton::Left => Some("left"),
        MouseButton::Right => Some("right"),
        MouseButton::Middle => Some("middle"),
        _ => None,
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .rounded_sm()
        .bg(c("surface"))
        .hover(|d| d.bg(c("selection")))
        .cursor_pointer()
        .child(label)
        .on_click(handler)
}

impl AppWindow {
    pub(super) fn ask_desktop_close(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        self.desktop_records()?;
        if !self.desktops.slots.contains_key(pane) {
            self.start_desktop(pane, false, None, window, cx)?;
        }
        self.model.focus_pane(pane);
        self.release_desktop(pane, false, cx);
        self.desktops.slots.get_mut(pane).unwrap().confirm = Some(Confirm::Close);
        self.sync(window, cx);
        Ok(())
    }

    pub(in crate::window) fn desktop_close_guard(
        &mut self,
        name: &str,
        args: &Value,
        person: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Value> {
        if !matches!(name, "pane.close" | "tab.close" | "space.close") {
            return None;
        }
        let targets: Vec<String> = match name {
            "pane.close" => Self::owned(args, "pane")
                .or_else(|| self.model.focused_pane())
                .filter(|pane| owner(&self.model, pane).is_some())
                .into_iter()
                .collect(),
            "tab.close" => Self::owned(args, "id")
                .or_else(|| self.model.active_tab().map(|tab| tab.id.clone()))
                .and_then(|tab| self.model.tab(&tab))
                .into_iter()
                .flat_map(|tab| tab.root.walk())
                .filter(|node| desktop_node(node))
                .map(|node| node.id.clone())
                .collect(),
            "space.close" => Self::owned(args, "id")
                .or_else(|| self.model.active.clone())
                .and_then(|space| self.model.space(&space))
                .into_iter()
                .flat_map(|space| &space.tabs)
                .flat_map(|tab| tab.root.walk())
                .filter(|node| desktop_node(node))
                .map(|node| node.id.clone())
                .collect(),
            _ => return None,
        };
        if targets.is_empty() {
            return None;
        }
        if let Err(error) = self.desktop_records() {
            return Some(json!({"error":format!("{error:#}")}));
        }
        let pane = targets
            .into_iter()
            .find(|pane| self.desktops.records.get(pane).is_some_and(|record| record.attachment.is_none()))?;
        if !person || name != "pane.close" {
            return Some(
                json!({"error":"Close each owned Desktop with its toolbar before closing this pane, tab or space"}),
            );
        }
        Some(match self.ask_desktop_close(&pane, window, cx) {
            Ok(()) => json!({"confirm":true}),
            Err(error) => json!({"error":format!("{error:#}")}),
        })
    }

    pub(super) fn release_desktop(&mut self, pane: &str, revoke: bool, cx: &mut Context<Self>) {
        let Some(slot) = self.desktops.slots.get_mut(pane) else {
            return;
        };
        if slot.taking || revoke {
            slot.taking = false;
            slot.desktop.release();
            if revoke {
                slot.grant = None;
                if let Some(approval) = slot.approval.take() {
                    let _ = approval.reply.send(json!({"error":"Desktop access revoked"}));
                }
            }
            cx.notify();
        }
    }

    fn focus_desktop(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.model.focus_pane(pane);
        self.focused_pane = Some(pane.to_owned());
        self.synced_model_pane = self.model.focused_pane();
        if let Some(slot) = self.desktops.slots.get(pane) {
            slot.focus.focus(window, cx);
        }
        self.publish(cx);
        self.save();
        cx.notify();
    }

    fn take_desktop(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || !self
                .desktops
                .slots
                .get(pane)
                .is_some_and(Slot::can_take)
        {
            return;
        }
        self.focus_desktop(pane, window, cx);
        let slot = self.desktops.slots.get_mut(pane).unwrap();
        slot.confirm = None;
        slot.desktop.release();
        slot.modifiers = Modifiers::default();
        slot.taking = true;
        cx.notify();
    }

    fn approve_desktop(&mut self, pane: &str, approve: bool, cx: &mut Context<Self>) {
        let Some(slot) = self.desktops.slots.get_mut(pane) else {
            return;
        };
        let Some(approval) = slot.approval.take() else {
            return;
        };
        let token = (approve && Instant::now() < approval.expires)
            .then(desktop::secret)
            .transpose();
        match token {
            Ok(Some(token)) => {
                let mode = if approval.control { "control" } else { "observe" };
                if approval
                    .reply
                    .send(json!({"pane":pane,"mode":mode,"token":token}))
                    .is_ok()
                {
                    if !slot.taking {
                        slot.desktop.release();
                    }
                    slot.grant = Some(Grant {
                        secret: token,
                        control: approval.control,
                        creator: false,
                    });
                }
            }
            Ok(None) => {
                let _ = approval.reply.send(json!({"error":"Desktop access not approved"}));
            }
            Err(error) => {
                let _ = approval.reply.send(json!({"error":error.to_string()}));
            }
        }
        cx.notify();
    }

    fn human(&mut self, pane: &str, op: &str, params: Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.desktops.slots.get(pane) else {
            return;
        };
        if !slot.taking || !window.is_window_active() || !slot.focus.is_focused(window) {
            return;
        }
        if let Err(err) = slot.desktop.submit(op, params, None)
            && op != "input.move"
        {
            self.release_desktop(pane, false, cx);
            self.command_error("Desktop input stopped", &err.to_string(), window, cx);
        }
    }

    fn desktop_pixel(&self, pane: &str, position: Point<Pixels>) -> Option<(u16, u16)> {
        let slot = self.desktops.slots.get(pane)?;
        let &(width, height, _) = slot.image.as_ref()?;
        pixel(slot.surface.get(), position, width, height)
    }

    fn desktop_toolbar_action(&mut self, pane: &str, op: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.do_desktop_toolbar_action(pane, op, window, cx) {
            self.command_error("Desktop", &format!("{error:#}"), window, cx);
        }
        cx.notify();
    }

    fn do_desktop_toolbar_action(
        &mut self,
        pane: &str,
        op: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self.desktops.records.get(pane).is_some_and(|record| record.attachment.is_some()) {
            match op {
                "detach-pane" => {
                    self.run("pane.close", json!({"pane":pane}), window, cx);
                    return Ok(());
                }
                "reconnect" => {
                    self.release_desktop(pane, false, cx);
                    if let Some(slot) = self.desktops.slots.get_mut(pane) {
                        if let Some((_, _, image)) = slot.image.take() {
                            let _ = window.drop_image(image);
                        }
                        slot.state = json!({"status":"connecting"});
                    }
                }
                _ => bail!("This operation is unavailable on an external ADM session"),
            }
        }
        if op == "reconnect" {
            if self
                .desktops
                .slots
                .get(pane)
                .is_some_and(|slot| slot.desktop.submit("reconnect", Value::Null, None).is_ok())
            {
                return Ok(());
            }
            self.stop_desktop(pane, window);
            return self.start_desktop(pane, false, None, window, cx);
        }
        self.release_desktop(pane, false, cx);
        let slot = self.desktops.slots.get_mut(pane).context("Desktop not connected")?;
        match op {
            "restart.ask" => slot.confirm = Some(Confirm::Restart),
            "close.ask" => slot.confirm = Some(Confirm::Close),
            "cancel" => slot.confirm = None,
            "confirm" => {
                let confirm = slot.confirm.take().context("Desktop confirmation expired")?;
                let record = &self.desktops.records[pane];
                let action = if confirm == Confirm::Close { "close" } else { "restart" };
                self.desktop_work(
                    pane,
                    action,
                    json!({"width":record.width,"height":record.height}),
                    None,
                    window,
                    cx,
                )?;
            }
            "resolution" => {
                let (width, height) = if slot.state["width"] == 1280 {
                    (960, 540)
                } else {
                    (1280, 720)
                };
                self.desktop_work(pane, "resize", json!({"width":width,"height":height}), None, window, cx)?;
            }
            "screenshot" => {
                let (send, result) = async_channel::bounded(1);
                slot.desktop.submit("screenshot", json!({}), Some(send))?;
                cx.spawn_in(window, async move |this, cx| {
                    let result = async {
                        let reply = result.recv().await?;
                        if let Some(err) = reply["error"].as_str() {
                            bail!("{err}");
                        }
                        let data = STANDARD.decode(reply["data"].as_str().context("No screenshot data")?)?;
                        let path = mods::app_dir().join(format!("desktop-{}.png", desktop::secret()?));
                        desktop::private_file(&path)?.write_all(&data)?;
                        Ok::<_, anyhow::Error>(path)
                    }
                    .await;
                    let _ = this.update_in(cx, |this, window, cx| match result {
                        Ok(path) => this.open_overlay(
                            mods::new_overlay_id(),
                            json!({"kind":"toast","notification":{"title":"Desktop screenshot saved","body":path}}),
                            window,
                            cx,
                        ),
                        Err(err) => this.command_error("Desktop screenshot", &format!("{err:#}"), window, cx),
                    });
                })
                .detach();
            }
            _ => bail!("Unknown desktop toolbar action"),
        }
        Ok(())
    }

    pub(in crate::window) fn render_desktop(&self, pane: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(slot) = self.desktops.slots.get(pane) else {
            let message = if self.desktops.records.contains_key(pane) {
                "Desktop unavailable: original runtime or paired machine is not ready"
            } else {
                "Desktop unavailable: no private ownership record in this app"
            };
            let pane = pane.to_owned();
            return div()
                .size_full()
                .p_2()
                .child(message)
                .when(self.desktops.records.contains_key(&pane), |el| {
                    el.child(button(
                        "retry-desktop",
                        "Reconnect",
                        cx.listener(move |this, _, window, cx| {
                            this.desktop_toolbar_action(&pane, "reconnect", window, cx)
                        }),
                    ))
                })
                .into_any_element();
        };
        let status = slot.state["error"]
            .as_str()
            .or_else(|| slot.state["input_error"].as_str())
            .or_else(|| slot.state["reason"].as_str())
            .or_else(|| slot.state["status"].as_str())
            .unwrap_or("Unknown");
        let mode = if slot.taking {
            "Human control (Ctrl+Shift+Escape to revoke)"
        } else if slot.grant.as_ref().is_some_and(|grant| grant.control) {
            "Observe · agent control"
        } else {
            "Observe"
        };
        let dims = slot
            .image
            .as_ref()
            .map(|(width, height, _)| (*width, *height))
            .or_else(|| {
                Some((
                    slot.state["width"].as_u64()? as u16,
                    slot.state["height"].as_u64()? as u16,
                ))
            });
        let action = |id, label| {
            let pane = pane.to_owned();
            button(
                id,
                label,
                cx.listener(move |this, _, window, cx| this.desktop_toolbar_action(&pane, id, window, cx)),
            )
        };
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .p_1()
            .bg(c("background"))
            .text_sm()
            .child(format!(
                "{}{mode} · {}",
                if slot.attached { "External Desktop · " } else { "" },
                dims.map_or_else(|| "–".into(), |(width, height)| format!("{width}×{height}"))
            ))
            .when(
                !slot.taking && slot.can_take(),
                |el| {
                    let pane = pane.to_owned();
                    el.child(button(
                        "take-desktop",
                        "Take control",
                        cx.listener(move |this, _, window, cx| this.take_desktop(&pane, window, cx)),
                    ))
                },
            )
            .when(slot.taking || slot.grant.is_some() || slot.approval.is_some(), |el| {
                let pane = pane.to_owned();
                let label = if slot.taking {
                    "Release / revoke all"
                } else {
                    "Revoke access"
                };
                el.child(button(
                    "revoke-desktop",
                    label,
                    cx.listener(move |this, _, _, cx| this.release_desktop(&pane, true, cx)),
                ))
            })
            .child(action("reconnect", "Reconnect"))
            .when(slot.attached, |el| el.child(action("detach-pane", "Detach pane")))
            .when(!slot.attached, |el| {
                el.when(slot.state["capabilities"]["resize"] == true, |el| {
                    el.child(action("resolution", "Resolution"))
                })
                .when(slot.state["capabilities"]["screenshot"] == true, |el| {
                    el.child(action("screenshot", "Screenshot"))
                })
                .child(action("restart.ask", "Restart"))
                .child(action("close.ask", "Close"))
            });
        let confirmation = slot.confirm.map(|confirm| {
            div()
                .p_1()
                .flex()
                .items_center()
                .gap_2()
                .child(WARNING)
                .child(action(
                    "confirm",
                    if confirm == Confirm::Close {
                        "Destroy desktop"
                    } else {
                        "Destroy and restart"
                    },
                ))
                .child(action("cancel", "Cancel"))
        });
        let approval = slot.approval.as_ref().map(|approval| {
            let decision = |id, label, allow| {
                let pane = pane.to_owned();
                button(
                    id,
                    label,
                    cx.listener(move |this, _, _, cx| this.approve_desktop(&pane, allow, cx)),
                )
            };
            div()
                .p_1()
                .flex()
                .items_center()
                .gap_2()
                .child(format!(
                    "{} requests {}",
                    approval.who,
                    if approval.control {
                        "control (including app launches and workspace clipboard)"
                    } else {
                        "observe access (including screenshots and private clipboard)"
                    }
                ))
                .child(decision("approve-desktop", "Approve", true))
                .child(decision("deny-desktop", "Deny", false))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(c("foreground"))
            .child(toolbar)
            .when(slot.attached && slot.can_take(), |el| {
                el.child(div().px_2().text_xs().child(
                    "Pause independent ADM automation before taking control. Other ADM clients can still send input when nothing is held.",
                ))
            })
            .child(div().px_2().text_xs().child(status.to_owned()))
            .children(confirmation)
            .children(approval)
            .child(self.desktop_surface(pane, slot, cx))
            .into_any_element()
    }

    fn desktop_surface(&self, pane: &str, slot: &Slot, cx: &mut Context<Self>) -> Stateful<Div> {
        let surface = slot.surface.clone();
        let picture = slot.image.clone();
        let painted = canvas(
            move |bounds, _, _| {
                let fitted = picture.as_ref().map(|(width, height, _)| fit(bounds, *width, *height));
                surface.set(fitted.unwrap_or_default());
                picture.zip(fitted)
            },
            |bounds, paint, window, _| {
                if let Some(((_, _, image), fitted)) = paint {
                    let _ = window.paint_image(bounds, fitted, Corners::default(), image, 0, false);
                }
            },
        )
        .size_full();
        let pane: SharedString = pane.to_owned().into();
        let mut el = div()
            .id("desktop-surface")
            .flex_1()
            .min_h_0()
            .bg(rgb(0))
            .overflow_hidden()
            .track_focus(&slot.focus)
            .child(painted);
        {
            let pane = pane.clone();
            el = el.on_any_mouse_down(cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.focus_desktop(&pane, window, cx);
                let taking = this.desktops.slots.get(pane.as_str()).is_some_and(|slot| slot.taking);
                if !taking {
                    if ev.button == MouseButton::Right {
                        this.open_menu("pane", json!({"pane":pane.as_str()}), Some(ev.position), window, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                if let Some((x, y)) = this.desktop_pixel(&pane, ev.position)
                    && let Some(button) = button_name(ev.button)
                {
                    this.human(
                        &pane,
                        "pointer.button",
                        json!({"x":x,"y":y,"button":button,"state":"down"}),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }));
        }
        for mouse in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let pane_up = pane.clone();
            let pane_out = pane.clone();
            el = el
                .on_mouse_up(
                    mouse,
                    cx.listener(move |this, ev: &MouseUpEvent, window, cx| {
                        let button = button_name(mouse).unwrap();
                        if let Some((x, y)) = this.desktop_pixel(&pane_up, ev.position) {
                            this.human(
                                &pane_up,
                                "pointer.button",
                                json!({"x":x,"y":y,"button":button,"state":"up"}),
                                window,
                                cx,
                            );
                        } else {
                            this.human(
                                &pane_up,
                                "input.button",
                                json!({"button":button,"state":"up"}),
                                window,
                                cx,
                            );
                        }
                    }),
                )
                .on_mouse_up_out(
                    mouse,
                    cx.listener(move |this, _, window, cx| {
                        this.human(
                            &pane_out,
                            "input.button",
                            json!({"button":button_name(mouse),"state":"up"}),
                            window,
                            cx,
                        );
                    }),
                );
        }
        {
            let pane = pane.clone();
            el = el.on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                if let Some((x, y)) = this.desktop_pixel(&pane, ev.position) {
                    this.human(&pane, "input.move", json!({"x":x,"y":y}), window, cx);
                }
            }));
        }
        {
            let pane = pane.clone();
            el = el.on_scroll(cx.listener(move |this, ev: &ScrollEvent, window, cx| {
                if this.desktop_pixel(&pane, ev.position).is_some()
                    && this.desktops.slots.get(pane.as_str()).is_some_and(|slot| slot.taking)
                {
                    let delta = ev.delta.pixel_delta(px(18.));
                    let ticks = |pixels: Pixels| (-(f32::from(pixels) / 18.).round() as i32).clamp(-120, 120);
                    this.human(
                        &pane,
                        "input.scroll",
                        json!({"dx":ticks(delta.x),"dy":ticks(delta.y)}),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }));
        }
        {
            let pane = pane.clone();
            el = el.on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                let modifiers = ev.keystroke.modifiers;
                if ev.keystroke.key == "escape" && modifiers.control && modifiers.shift {
                    this.release_desktop(&pane, true, cx);
                    cx.stop_propagation();
                } else if this.desktops.slots.get(pane.as_str()).is_some_and(|slot| slot.taking) {
                    if !modifiers.modified()
                        && let Some(text) = ev.keystroke.key_char.as_ref().filter(|text| !text.is_ascii())
                    {
                        this.human(&pane, "input.type", json!({"text":text}), window, cx);
                    } else if let Some(key) = keysym(&ev.keystroke.key)
                        && !ev.is_held
                    {
                        this.human(&pane, "input.keyState", json!({"key":key,"state":"down"}), window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }));
        }
        {
            let pane = pane.clone();
            el = el.on_key_up(cx.listener(move |this, ev: &KeyUpEvent, window, cx| {
                if let Some(key) = keysym(&ev.keystroke.key) {
                    this.human(&pane, "input.keyState", json!({"key":key,"state":"up"}), window, cx);
                }
            }));
        }
        el.on_modifiers_changed(cx.listener(move |this, ev: &ModifiersChangedEvent, window, cx| {
            let Some(slot) = this.desktops.slots.get_mut(pane.as_str()) else {
                return;
            };
            if !slot.taking || !slot.focus.is_focused(window) {
                return;
            }
            let prev = std::mem::replace(&mut slot.modifiers, ev.modifiers);
            for (key, old, down) in [
                ("Control_L", prev.control, ev.modifiers.control),
                ("Shift_L", prev.shift, ev.modifiers.shift),
                ("Alt_L", prev.alt, ev.modifiers.alt),
                ("Super_L", prev.platform, ev.modifiers.platform),
            ] {
                if old != down {
                    this.human(
                        &pane,
                        "input.keyState",
                        json!({"key":key,"state":if down { "down" } else { "up" }}),
                        window,
                        cx,
                    );
                }
            }
        }))
    }
}

#[::core::prelude::v1::test]
fn letterboxed_pointer_ignores_bars_and_exact_right_edge() {
    let display = fit(
        Bounds::new(point(px(10.), px(10.)), size(px(400.), px(400.))),
        1280,
        720,
    );
    assert_eq!(pixel(display, point(px(210.), px(210.)), 1280, 720), Some((640, 360)));
    assert_eq!(pixel(display, point(px(20.), px(15.)), 1280, 720), None);
    assert_eq!(pixel(display, point(px(410.), px(210.)), 1280, 720), None);
}

#[::core::prelude::v1::test]
fn authorization_defaults_to_observe() {
    assert!(read_only("window.list"));
    assert!(!read_only("window.close"));
    assert!(!allowed("window.capture"));
    assert!(!allowed("pointer.button"));
    assert_eq!(keysym("enter").as_deref(), Some("Return"));
    assert_eq!(keysym("é"), None);
    assert_eq!(keysym("-").as_deref(), Some("minus"));
}
