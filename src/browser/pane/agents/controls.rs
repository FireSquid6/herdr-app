use super::*;

impl BrowserPane {
    fn decide(&mut self, tab: &str, created: Instant, allow: bool, cx: &mut Context<Self>) {
        if !self.visible || self.tabs.selected != tab {
            return;
        }
        let origin = self.page_origin(tab).ok();
        let Some(session) = self.agents.get_mut(tab) else {
            return;
        };
        if session.prompt.as_ref().is_none_or(|p| p.created != created) {
            return;
        }
        let prompt = session.prompt.take().unwrap();
        cx.notify();
        if !allow
            || created.elapsed() >= Duration::from_secs(60)
            || origin.as_ref() != Some(&session.origin)
        {
            fail(prompt.reply, "Approval denied or expired");
            if session.grants.is_empty() {
                self.agents.remove(tab);
            }
            return;
        }
        match prompt.action {
            Approval::Attach(grant) => {
                let result = json!({"pane":self.options.pane,"tab":tab,"token":grant.token});
                if prompt.reply.send(result).is_err() {
                    return;
                }
                session.record(format!("Attached {}", grant.name));
                session.grants.push(grant);
            }
            Approval::Once(mut request, selection) => {
                if let Some(selection) = selection {
                    match selection.approve() {
                        Ok(snapshot) => {
                            request["path"] = json!(snapshot.0);
                            session.uploads.push(snapshot);
                        }
                        Err(error) => {
                            fail(prompt.reply, &error.to_string());
                            return;
                        }
                    }
                }
                if let Err(error) = self.dispatch_agent(tab, &mut request, prompt.reply.clone(), cx)
                {
                    fail(prompt.reply, &error.to_string());
                }
            }
        }
    }

    pub(in crate::browser::pane) fn agent_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.agents.is_empty() {
            return None;
        }
        let tab = self.tabs.selected.clone();
        let session = self.agents.get(&tab);
        let mut bar = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(rgb(0x213650))
            .text_color(rgb(0xf6fbff))
            .text_size(px(13.));
        let button = |label: &'static str| {
            div()
                .id(label)
                .cursor_pointer()
                .rounded_sm()
                .px_2()
                .py_1()
                .bg(rgb(0x385774))
                .hover(|button| button.bg(rgb(0x50789c)))
                .child(label)
        };
        let mut actions = div().flex().flex_wrap().gap_2().items_center();
        if let Some(session) = session {
            if let Some(prompt) = session.prompt.as_ref() {
                let created = prompt.created;
                bar = bar
                    .child(format!(
                        "Agent request (self-reported) · {}",
                        session.origin
                    ))
                    .child(prompt.label.clone())
                    .child("Shares page content and screenshots. Only approve a trusted agent.");
                for (label, allow) in [("Deny", false), ("Allow", true)] {
                    let tab = tab.clone();
                    actions = actions.child(button(label).on_click(
                        cx.listener(move |this, _, _, cx| this.decide(&tab, created, allow, cx)),
                    ));
                }
            } else {
                let names = session
                    .grants
                    .iter()
                    .map(Grant::label)
                    .collect::<Vec<_>>()
                    .join(" · ");
                let state = if session.paused { "Paused" } else { "Agent" };
                bar = bar.child(format!("{state}: {names} · {}", session.origin));
                let paused = session.paused;
                let selected = tab.clone();
                if session.show_history {
                    bar = bar.child(
                        div()
                            .id("browser-agent-history")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .children(
                                session
                                    .history
                                    .iter()
                                    .rev()
                                    .map(|line| div().child(line.clone())),
                            ),
                    );
                }
                actions = actions.child(
                    button(if session.show_history {
                        "Hide history"
                    } else {
                        "History"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(session) = this.agents.get_mut(&selected) {
                            session.show_history = !session.show_history;
                            cx.notify();
                        }
                    })),
                );
                actions = actions.child(button(if paused { "Resume" } else { "Pause" }).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if this.tabs.selected != tab {
                            return;
                        }
                        if paused {
                            if let Some(session) = this.agents.get_mut(&tab) {
                                session.paused = false;
                                session.record("Resumed".into());
                                cx.notify();
                            }
                        } else {
                            this.user_takeover(cx);
                        }
                    }),
                ));
            }
        }
        let count = self.agents.len();
        actions = actions.child(button("Revoke all").on_click(cx.listener(|this, _, _, cx| {
            this.revoke_all(cx);
        })));
        if count > 1 || session.is_none() {
            actions = actions.child(format!("{count} agent tabs"));
        }
        if let Some(last) = session.and_then(|s| s.history.back()) {
            actions = actions.child(last.clone());
        }
        Some(bar.child(actions).into_any_element())
    }
}
