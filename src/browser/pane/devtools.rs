use super::{BrowserPane, Ordering};
use crate::browser::devtools::Inspector;
use cef::{ImplBrowser, ImplFrame};
use gpui::{
    AnyElement, Context, FocusHandle, KeyDownEvent, Modifiers, MouseButton, ScrollHandle, Window,
    div, prelude::*, px, relative, rgb,
};
use std::time::Instant;

#[derive(PartialEq, Eq)]
struct Target {
    browser: i32,
    frame: String,
    document: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Elements,
    Console,
    Network,
}

pub(super) struct DevTools {
    target: Target,
    focus: FocusHandle,
    scroll: ScrollHandle,
    panel: Panel,
    inspector: Inspector,
}

impl DevTools {
    fn step_element(&mut self, up: bool) {
        if self.panel != Panel::Elements {
            return;
        }
        let current = self
            .inspector
            .nodes
            .iter()
            .position(|node| Some(node.id) == self.inspector.selected);
        let next = current.map_or(0, |index| {
            if up {
                index.saturating_sub(1)
            } else {
                index + 1
            }
        });
        if let Some(node) = self.inspector.nodes.get(next) {
            self.inspector.select(node.id);
            self.scroll.scroll_to_item(next);
        }
    }
}

impl BrowserPane {
    fn devtools_target(&self) -> Option<(Target, &cef::Browser)> {
        if self.options.remote
            || self.closed
            || !self.visible
            || self.error.is_some()
            || self.url == "about:blank"
            || self.shared.closing.load(Ordering::Acquire)
            || self.shared.closed.load(Ordering::Acquire)
        {
            return None;
        }
        let browser = self
            .browser
            .as_ref()
            .filter(|browser| browser.is_valid() != 0)?;
        let frame = browser.main_frame().filter(|frame| frame.is_valid() != 0)?;
        let status = self.shared.status.lock().ok()?;
        if status.certificate_error { return None; }
        let target = Target {
            browser: browser.identifier(),
            frame: cef::CefString::from(&frame.identifier()).to_string(),
            document: status.navigation_epoch,
        };
        Some((target, browser))
    }

    pub fn open_devtools(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (target, browser) = self
            .devtools_target()
            .ok_or("DevTools requires a live local browser page")?;
        if let Some(tools) = self
            .devtools
            .as_ref()
            .filter(|tools| tools.target == target)
        {
            tools.focus.focus(window, cx);
        } else {
            let browser = browser.clone();
            self.close_devtools(window, cx);
            let mut inspector = Inspector::new(&browser).map_err(|err| err.to_string())?;
            inspector.refresh();
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            self.devtools = Some(DevTools {
                target,
                focus,
                panel: Panel::Elements,
                scroll: ScrollHandle::new(),
                inspector,
            });
        }
        self.dismiss_context(cx);
        cx.notify();
        Ok(())
    }

    fn with_devtools(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut DevTools),
    ) {
        let target = self.devtools_target().map(|(target, _)| target);
        let Some(tools) = self.devtools.as_mut() else {
            return;
        };
        if target.as_ref() != Some(&tools.target) {
            self.close_devtools(window, cx);
            return;
        }
        action(tools);
        tools.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_devtools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tools) = self.devtools.take() else {
            return;
        };
        if self.visible && tools.focus.is_focused(window) {
            self.page_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn tick_devtools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tools) = self.devtools.as_ref() else {
            return;
        };
        if !self
            .devtools_target()
            .is_some_and(|(target, _)| tools.target == target)
        {
            self.close_devtools(window, cx);
            return;
        }
        if self
            .devtools
            .as_mut()
            .is_some_and(|tools| tools.inspector.update(Instant::now()))
        {
            cx.notify();
        }
    }

    pub(super) fn render_devtools(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tools = self.devtools.as_ref()?;
        let button = |label: &'static str, selected| {
            div()
                .id(label)
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(rgb(if selected { 0x4b5c77 } else { 0x374358 }))
                .hover(|style| style.bg(rgb(0x5b6c87)))
                .cursor_pointer()
                .child(label)
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1();
        for (label, panel) in [
            ("Elements", Panel::Elements),
            ("Console", Panel::Console),
            ("Network", Panel::Network),
        ] {
            bar = bar.child(button(label, tools.panel == panel).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.with_devtools(window, cx, |tools| {
                        tools.panel = panel;
                        tools.scroll = ScrollHandle::new();
                    });
                },
            )));
        }
        if tools.panel == Panel::Elements {
            bar = bar.child(button("Refresh", false).on_click(cx.listener(
                |this, _, window, cx| {
                    this.with_devtools(window, cx, |tools| tools.inspector.refresh());
                },
            )));
        }
        let header = format!(
            "DevTools · Workspace {} · Tab {} · {}",
            self.options.workspace, self.tabs.selected, self.url
        );
        let panel = div()
            .id("browser-devtools")
            .track_focus(&tools.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if let Some(tools) = &this.devtools {
                        tools.focus.focus(window, cx);
                    }
                }),
            )
            .flex_none()
            .h(relative(0.45))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0x202838))
            .text_color(rgb(0xf0f4ff))
            .text_sm()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers != Modifiers::default() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => this.close_devtools(window, cx),
                    "r" => this.with_devtools(window, cx, |tools| tools.inspector.refresh()),
                    "1" | "2" | "3" => this.with_devtools(window, cx, |tools| {
                        tools.panel = match event.keystroke.key.as_str() {
                            "1" => Panel::Elements,
                            "2" => Panel::Console,
                            _ => Panel::Network,
                        };
                        tools.scroll = ScrollHandle::new();
                    }),
                    "up" | "down" => this.with_devtools(window, cx, |tools| {
                        tools.step_element(event.keystroke.key == "up");
                    }),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(div().flex_1().min_w_0().truncate().child(header))
                    .child(button("Close", false).on_click(
                        cx.listener(|this, _, window, cx| this.close_devtools(window, cx)),
                    )),
            )
            .child(bar)
            .child(div().flex_none().px_2().pb_1().text_xs().child(
                "1–3: switch panel · R: refresh Elements · ↑↓: select element · Esc: close",
            ));
        Some(
            panel
                .child(Self::devtools_body(tools, cx))
                .into_any_element(),
        )
    }

    fn devtools_body(tools: &DevTools, cx: &mut Context<Self>) -> AnyElement {
        let inspector = &tools.inspector;
        let scroll = div()
            .id("devtools-content")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&tools.scroll)
            .px_2()
            .font_family("monospace");
        if tools.panel != Panel::Elements {
            let rows = inspector.diagnostics(tools.panel == Panel::Network);
            return scroll
                .when(rows.is_empty(), |area| {
                    area.child("No events captured yet.")
                })
                .children(rows.into_iter().map(|row| div().child(row)))
                .into_any_element();
        }
        let elements = scroll.children(inspector.nodes.iter().map(|node| {
            let id = node.id;
            div()
                .id(("devtools-node", id as usize))
                .pl(px((node.depth * 12) as f32))
                .truncate()
                .cursor_pointer()
                .when(inspector.selected == Some(id), |row| row.bg(rgb(0x4b5c77)))
                .hover(|row| row.bg(rgb(0x374358)))
                .child(node.label.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.with_devtools(window, cx, |tools| tools.inspector.select(id));
                }))
        }));
        let details = div()
            .id("devtools-computed-style")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .px_2()
            .child("Computed styles")
            .when(!inspector.status.is_empty(), |area| {
                area.child(div().child(inspector.status.clone()))
            })
            .when(
                inspector.selected.is_none() && inspector.status.is_empty(),
                |area| area.child(div().child("Select an element.")),
            )
            .children(
                inspector
                    .styles
                    .iter()
                    .map(|style| div().font_family("monospace").child(style.clone())),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(elements)
            .child(details)
            .into_any_element()
    }
}
