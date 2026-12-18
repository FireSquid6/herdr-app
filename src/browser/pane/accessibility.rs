use super::*;
use crate::browser::accessibility::{Projection, Target, Tree};
use std::time::Instant;

pub(super) fn is_page_tab(mods: &Modifiers) -> bool {
    !mods.alt && !mods.control && !mods.platform && !mods.function
}

impl BrowserPane {
    fn local_accessibility_epoch(&self) -> Option<u64> {
        if self.options.remote
            || !self.visible
            || self.closed
            || self.url == "about:blank"
            || self.shared.closed.load(Ordering::Acquire)
        {
            return None;
        }
        let status = self.shared.status.lock().ok()?;
        (!status.loading && !status.failed && !status.certificate_error && status.navigation_epoch != 0)
            .then_some(status.navigation_epoch)
    }

    pub(super) fn clear_accessibility(&mut self, cx: &mut Context<Self>) {
        if let Some(projection) = self.accessibility.take() {
            if let Some(host) = self.host() {
                projection.retire(&host);
            }
            self.page_view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn tick_accessibility(&mut self, window: &Window, cx: &mut Context<Self>) {
        let epoch = window
            .is_a11y_active()
            .then(|| self.local_accessibility_epoch())
            .flatten();
        if self
            .accessibility
            .as_ref()
            .is_some_and(|ax| Some(ax.epoch) != epoch || ax.detached())
        {
            self.clear_accessibility(cx);
        }
        let (Some(epoch), Some(host)) = (epoch, self.host()) else {
            return;
        };
        let now = Instant::now();
        if self.accessibility.is_none() {
            self.accessibility = Projection::new(&host, epoch, now);
        }
        if self
            .accessibility
            .as_mut()
            .is_some_and(|ax| ax.tick(&host, now))
        {
            self.page_view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn accessibility_tree(&self) -> Option<(i32, Rc<Tree>)> {
        let ax = self.accessibility.as_ref()?;
        if Some(ax.epoch) != self.local_accessibility_epoch() || ax.detached() {
            return None;
        }
        Some((ax.id, ax.tree.clone()?))
    }

    pub(super) fn accessibility_action(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(epoch), Some(host)) = (self.local_accessibility_epoch(), self.host()) else {
            return;
        };
        if !window.is_window_active() || !window.is_a11y_active() {
            return;
        }
        let Some(ax) = self.accessibility.as_mut().filter(|ax| ax.epoch == epoch) else {
            return;
        };
        if ax.act(&host, target, Instant::now()) {
            self.user_takeover(cx);
            if target.action == AccessibleAction::Focus {
                self.page_focus.focus(window, cx);
            }
        }
    }

    pub(crate) fn local_page_tab(
        &mut self,
        mods: &Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.options.remote
            || !self.visible
            || self.url == "about:blank"
            || !self.page_focus.is_focused(window)
            || !is_page_tab(mods)
        {
            return false;
        }
        let Some(host) = self.input_host() else {
            return false;
        };
        self.user_takeover(cx);
        self.dismiss_context(cx);
        for type_ in [cef::KeyEventType::RAWKEYDOWN, cef::KeyEventType::KEYUP] {
            host.send_key_event(Some(&cef::KeyEvent {
                type_,
                windows_key_code: 9,
                modifiers: key_modifiers(mods),
                ..Default::default()
            }));
        }
        true
    }

    pub(super) fn drain_page_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let direction = self.shared.take_focus.swap(0, Ordering::AcqRel);
        if !self.visible || !self.page_focus.is_focused(window) {
            return;
        }
        match direction {
            1 => window.focus_next(cx),
            -1 => window.focus_prev(cx),
            _ => {}
        }
    }
}
