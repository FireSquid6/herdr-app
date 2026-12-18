use super::browser_panes::{model_browser_tabs, workspace_browser};
use super::*;
use crate::{browser_tabs::BrowserTabs, layout::Edge};

pub(super) type TabHitboxes = RefCell<HashMap<String, HashMap<String, Bounds<Pixels>>>>;

pub(super) struct BrowserTabDrag {
    pane: String,
    tab: String,
    slot: gpui::EntityId,
    workspace: String,
    layout_tab: String,
    down: Point<Pixels>,
    moving: bool,
    preview: Option<DropTarget>,
}

#[derive(Clone, Debug, PartialEq)]
enum DropTarget {
    Reorder { pane: String, index: usize },
    Pane { pane: String, edge: Option<Edge> },
}

fn strip_drop(
    tabs: &BrowserTabs,
    hits: &HashMap<String, Bounds<Pixels>>,
    at: Point<Pixels>,
) -> Option<Option<usize>> {
    let on_strip = |hit: &Bounds<Pixels>| {
        hit.size.width > px(0.) && (hit.origin.y..hit.origin.y + hit.size.height).contains(&at.y)
    };
    hits.values().any(on_strip).then(|| {
        tabs.items.iter().position(|tab| {
            hits.get(&tab.id)
                .is_some_and(|hit| on_strip(hit) && hit.contains(&at))
        })
    })
}

impl AppWindow {
    pub(crate) fn record_browser_tab_hitbox(&self, pane: &str, tab: &str, bounds: Bounds<Pixels>) {
        self.browser_tab_hitboxes
            .borrow_mut()
            .entry(pane.into())
            .or_default()
            .insert(tab.into(), bounds);
    }

    pub(crate) fn browser_tab_press(
        &mut self,
        pane: &str,
        tab: &str,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self
            .model
            .active_space()
            .filter(|space| space.machine.is_none())
        else {
            return;
        };
        let Some(layout_tab) = workspace.active_tab() else {
            return;
        };
        let Some(slot) = self.browsers.get(pane) else {
            return;
        };
        let drag = BrowserTabDrag {
            pane: pane.into(),
            tab: tab.into(),
            slot: slot.view.entity_id(),
            workspace: workspace.id.clone(),
            layout_tab: layout_tab.id.clone(),
            down: at,
            moving: false,
            preview: None,
        };
        if self.valid_browser_tab_drag(&drag) {
            self.browser_tab_drag = Some(drag);
            cx.stop_propagation();
        }
    }

    fn valid_browser_tab_drag(&self, drag: &BrowserTabDrag) -> bool {
        self.shows_tab()
            && !self
                .overlays
                .iter()
                .any(|overlay| overlay.kind.modal_keys())
            && self.model.active.as_deref() == Some(drag.workspace.as_str())
            && self.browsers.get(&drag.pane).is_some_and(|slot| {
                slot.view.entity_id() == drag.slot && slot.belongs_to(&self.model, &drag.pane)
            })
            && self.model.active_tab().is_some_and(|tab| {
                tab.id == drag.layout_tab
                    && tab.shown().visible_blocks().into_iter().any(|node| {
                        node.id == drag.pane
                            && workspace_browser(node)
                            && model_browser_tabs(node).is_some_and(|tabs| {
                                tabs.items.iter().any(|item| item.id == drag.tab)
                            })
                    })
            })
    }

    pub(super) fn cancel_browser_tab_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let canceled = self.browser_tab_drag.take().is_some();
        if canceled {
            cx.notify();
        }
        canceled
    }

    pub(super) fn check_browser_tab_drag(&mut self, cx: &mut Context<Self>) {
        if self
            .browser_tab_drag
            .as_ref()
            .is_some_and(|drag| !self.valid_browser_tab_drag(drag))
        {
            self.cancel_browser_tab_drag(cx);
        }
    }

    fn browser_tab_target(&self, drag: &BrowserTabDrag, at: Point<Pixels>) -> Option<DropTarget> {
        let bounds = self.bounds.borrow();
        let tab = self.model.active_tab()?;
        let nodes = tab.shown().visible_blocks();
        let (target, edge) = nodes
            .iter()
            .filter(|node| node.is_pane())
            .find_map(|node| {
                let edge = super::pane_drag::drop_zone(*bounds.get(&node.id)?, at)?;
                Some((*node, edge))
            })?;
        let source = tab.root.find(&drag.pane)?;
        let from = model_browser_tabs(source)?;
        let can_leave_source = from.items.len() > 1 || source.closable();
        let browser_target = workspace_browser(target);
        let hits = self.browser_tab_hitboxes.borrow();
        if browser_target
            && let Some(hits) = hits.get(&target.id)
            && let Some(index) = strip_drop(&model_browser_tabs(target)?, hits, at)
        {
            if target.id == drag.pane {
                return index.map(|index| DropTarget::Reorder {
                    pane: target.id.clone(),
                    index,
                });
            }
            return can_leave_source.then(|| DropTarget::Pane {
                pane: target.id.clone(),
                edge: None,
            });
        }
        if !can_leave_source || (from.items.len() == 1 && source.id == target.id) {
            return None;
        }
        (edge.is_some() || (browser_target && source.id != target.id)).then(|| DropTarget::Pane {
            pane: target.id.clone(),
            edge,
        })
    }

    pub(super) fn browser_tab_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.check_browser_tab_drag(cx);
        let Some(drag) = &self.browser_tab_drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.cancel_browser_tab_drag(cx);
            return false;
        }
        let distance = event.position - drag.down;
        if !drag.moving && distance.x.abs().max(distance.y.abs()) < settings::z(4.) {
            return false;
        }
        let preview = self.browser_tab_target(drag, event.position);
        let drag = self.browser_tab_drag.as_mut().unwrap();
        if !drag.moving || preview != drag.preview {
            drag.moving = true;
            drag.preview = preview;
            cx.notify();
        }
        true
    }

    pub(super) fn browser_tab_release(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.browser_tab_drag.take() else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if !window.is_window_hovered() || !self.valid_browser_tab_drag(&drag) {
            return;
        }
        if !drag.moving {
            let clicked = self
                .browser_tab_hitboxes
                .borrow()
                .get(&drag.pane)
                .and_then(|tabs| tabs.get(&drag.tab))
                .is_some_and(|hit| hit.contains(&event.position));
            if clicked {
                self.run(
                    "browser.tab.select",
                    json!({"pane":drag.pane,"tab":drag.tab}),
                    window,
                    cx,
                );
            }
            return;
        }
        let result = match self.browser_tab_target(&drag, event.position) {
            Some(DropTarget::Reorder { pane, index }) => {
                self.run(
                    "browser.tab.move",
                    json!({"pane":pane,"tab":drag.tab,"index":index}),
                    window,
                    cx,
                );
                return;
            }
            Some(DropTarget::Pane { pane, edge }) => {
                self.transfer_browser_tab(&drag.pane, Some(&drag.tab), &pane, edge, window, cx)
            }
            None => return,
        };
        match result {
            Ok(_) => {
                self.sync(window, cx);
                self.flush_documents(false, window, cx);
            }
            Err(reason) => self.command_error("Move browser tab", &reason, window, cx),
        }
    }

    pub(super) fn browser_tab_drag_layer(&self) -> AnyElement {
        let preview = self
            .browser_tab_drag
            .as_ref()
            .and_then(|drag| match drag.preview.as_ref()? {
                DropTarget::Reorder { .. } => None,
                DropTarget::Pane { pane, edge } => {
                    let label = if edge.is_some() {
                        "Split and move tab here"
                    } else {
                        "Move tab here"
                    };
                    Some((pane, *edge, label))
                }
            })
            .and_then(|(pane, edge, label)| {
                let bounds = *self.bounds.borrow().get(pane)?;
                Some(
                    super::pane_drag::drop_preview(bounds, edge)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .bg(c("background"))
                                .rounded(px(4.))
                                .px(px(8.))
                                .py(px(4.))
                                .child(label),
                        ),
                )
            });
        div()
            .absolute()
            .inset_0()
            .children(preview)
            .when(
                self.browser_tab_drag
                    .as_ref()
                    .is_some_and(|drag| drag.moving),
                |layer| layer.occlude().cursor(CursorStyle::ClosedHand),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserTabs, strip_drop};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn browser_tab_strip_gaps_are_not_split_zones() {
        let mut tabs = BrowserTabs::default();
        tabs.insert("first".into(), "about:blank".into());
        tabs.insert("second".into(), "about:blank".into());
        let hit = |left| Bounds::new(point(px(left), px(30.)), size(px(80.), px(20.)));
        let hits = [("first".into(), hit(0.)), ("second".into(), hit(90.))].into();
        assert_eq!(
            strip_drop(&tabs, &hits, point(px(100.), px(40.))),
            Some(Some(1))
        );
        assert_eq!(
            strip_drop(&tabs, &hits, point(px(85.), px(40.))),
            Some(None)
        );
        assert_eq!(strip_drop(&tabs, &hits, point(px(100.), px(10.))), None);
    }
}
