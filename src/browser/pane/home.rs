//! The start page is native UI. Neither websites nor the mod VM see the socket list.
use super::{BrowserEvent, BrowserPane, remote::Route};
use crate::settings::{browser, color_or_literal as color};
use gpui::{prelude::*, *};
use gpui_base::input::{Input, InputEvent, InputState};
use std::{collections::BTreeSet, net::IpAddr};

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Listener {
    port: u16,
    host: String,
    process: String,
}

fn listener(line: &str) -> Option<Listener> {
    let endpoint = line.split_whitespace().nth(3)?;
    let (address, port) = endpoint.rsplit_once(':')?;
    let host = match address {
        "*" | "0.0.0.0" | "[::]" | "127.0.0.1" | "[::1]" => "localhost".into(),
        other => {
            let ip: IpAddr = other.trim_matches(['[', ']']).parse().ok()?;
            let ip = ip.to_canonical();
            if !ip.is_loopback() {
                return None;
            }
            ip.to_string()
        }
    };
    let owners = line
        .split("(\"")
        .skip(1)
        .filter_map(|user| {
            let (name, details) = user.split_once("\",pid=")?;
            let pid = details.split_once(',')?.0.parse::<u32>().ok()?;
            Some(format!("{name} · PID {pid}"))
        })
        .collect::<BTreeSet<_>>();
    let process = if owners.is_empty() {
        "TCP listener".into()
    } else {
        owners.into_iter().collect::<Vec<_>>().join(", ")
    };
    Some(Listener {
        port: port.parse().ok()?,
        host,
        process,
    })
}

#[cfg(test)]
fn listeners() -> Result<BTreeSet<Listener>, String> {
    Ok(listener("LISTEN 0 128 127.0.0.1:5173 0.0.0.0:*")
        .into_iter()
        .collect())
}

#[cfg(not(test))]
fn listeners() -> Result<BTreeSet<Listener>, String> {
    let output = std::process::Command::new("ss")
        .args(["-H", "-ltnp"])
        .output()
        .map_err(|e| format!("Cannot list local services with ss: {e}"))?;
    if !output.status.success() {
        return Err("Could not read local TCP listeners.".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(listener)
        .collect())
}

pub(super) struct Home {
    owner: WeakEntity<BrowserPane>,
    route: Option<Result<Route, String>>,
    input: Entity<InputState>,
    services: Option<Result<BTreeSet<Listener>, String>>,
    scan: Option<Task<()>>,
}

impl Home {
    pub(super) fn new(
        owner: WeakEntity<BrowserPane>,
        route: Option<Result<Route, String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search Google"));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.search(window, cx);
            }
        })
        .detach();
        let mut home = Self {
            owner,
            route,
            input,
            services: None,
            scan: None,
        };
        home.refresh(cx);
        home
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.scan.is_some() && self.services.is_none() {
            return;
        }
        self.services = None;
        let route = self.route.clone();
        self.scan = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match route {
                        None => listeners(),
                        Some(Err(error)) => Err(error),
                        Some(Ok(route)) => route
                            .listeners()
                            .map(|text| text.lines().filter_map(listener).collect())
                            .map_err(|error| format!("Remote browser disconnected: {error:#}")),
                    }
                })
                .await;
            let _ = this.update(cx, |home, cx| {
                home.services = Some(result);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        if !query.trim().is_empty() {
            self.open(
                browser::search(query.trim(), browser::DEFAULT_SEARCH),
                window,
                cx,
            );
        }
    }

    fn open(&self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let home = cx.entity();
        let _ = self.owner.update(cx, |pane, cx| {
            if pane.closed || !pane.visible || pane.home.as_ref() != Some(&home) {
                return;
            }
            pane.page_focus.focus(window, cx);
            pane.navigate(url, window, cx);
            cx.emit(BrowserEvent::Navigated {
                tab: pane.tabs.selected.clone(),
                url: pane.current_url(),
            });
        });
    }
}

impl Render for Home {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .rounded_md()
                .px_3()
                .py_2()
                .bg(color("raised"))
                .hover(|style| style.bg(color("hover")))
        };
        let mut page = div()
            .id("browser-home")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .text_color(color("foreground"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .rounded_md()
                            .border_1()
                            .border_color(color("border"))
                            .bg(color("input"))
                            .px_3()
                            .py_2()
                            .child(Input::new(&self.input)),
                    )
                    .child(
                        button("google")
                            .child("Search Google")
                            .on_click(cx.listener(|this, _, window, cx| this.search(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mt_3()
                    .flex_none()
                    .child(div().text_lg().child(if self.route.is_some() {
                        "Remote localhost"
                    } else {
                        "Localhost"
                    }))
                    .child(
                        button("refresh")
                            .child("Refresh")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(color("muted"))
                    .flex_none()
                    .child("Listening TCP ports · Not all services speak HTTP"),
            );
        match &self.services {
            None => page.child(if self.route.is_some() {
                "Loading remote services…"
            } else {
                "Loading local services…"
            }),
            Some(Err(error)) => page.child(error.clone()),
            Some(Ok(services)) if services.is_empty() => page.child(if self.route.is_some() {
                "No remote services found."
            } else {
                "No local services found."
            }),
            Some(Ok(services)) => {
                for (index, service) in services.iter().enumerate() {
                    let target = format!("{}:{}", service.host, service.port);
                    let url = format!("http://{target}/");
                    page = page.child(
                        div()
                            .id(("local-service", index))
                            .flex_none()
                            .flex()
                            .gap_3()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|style| style.bg(color("hover")))
                            .child(div().flex_none().text_color(color("accent")).child(target))
                            .child(div().truncate().text_sm().child(service.process.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open(url.clone(), window, cx)
                            })),
                    );
                }
                page
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeSet, BrowserPane, listener};
    use gpui::TestAppContext;

    #[gpui::test]
    fn search_targets_only_the_current_blank_tab(cx: &mut TestAppContext) {
        cx.update(herdr_shell::init);
        let runtime = herdr_shell::ShellRuntime::new_isolated_with_components(
            crate::browser_chrome::components(),
        )
        .unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            BrowserPane::new(
                super::super::BrowserOptions {
                    workspace: "search-test".into(),
                    pane: "search-pane".into(),
                    url: "about:blank".into(),
                    tabs: Default::default(),
                    profile_root: Default::default(),
                    remote: false,
                    remote_core: None,
                    remote_machine: None,
                },
                runtime,
                window,
                cx,
            )
        });
        let home = view.update_in(cx, |pane, window, cx| {
            assert!(pane.home.is_none());
            let _ = pane.render_page(window, cx);
            assert!(pane.browser.is_none());
            pane.home.clone().unwrap()
        });
        let input = home.update(cx, |home, _| home.input.clone());
        input.update_in(cx, |input, window, cx| {
            input.set_value("rust.dev & λ", window, cx)
        });
        home.update_in(cx, |home, window, cx| home.search(window, cx));
        view.update_in(cx, |pane, window, cx| {
            assert_eq!(
                pane.current_url(),
                "https://www.google.com/search?q=rust.dev%20%26%20%CE%BB"
            );
            assert!(pane.home.is_none());
            pane.navigate("https://other.test".into(), window, cx);
        });
        home.update_in(cx, |home, window, cx| home.search(window, cx));
        view.update_in(cx, |pane, window, cx| {
            assert_eq!(pane.current_url(), "https://other.test");
            pane.close(window, cx);
        });
    }

    #[test]
    fn only_loopback_and_wildcard_listeners_are_offered_without_probing() {
        let rows = [
            "LISTEN 0 512 127.0.0.1:5173 0.0.0.0:* users:((\"dev server\",pid=12,fd=5))",
            "LISTEN 0 512 [::1]:5173 [::]:* users:((\"dev server\",pid=12,fd=6))",
            "LISTEN 0 128 *:8000 *:*",
            "LISTEN 0 128 0.0.0.0:3000 0.0.0.0:*",
            "LISTEN 0 128 [::]:8000 [::]:*",
            "LISTEN 0 128 127.0.0.53:53 0.0.0.0:*",
            "LISTEN 0 128 192.0.2.1:443 0.0.0.0:*",
            "invalid",
        ];
        let services: Vec<_> = rows
            .into_iter()
            .filter_map(listener)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(
            services.iter().map(|s| s.port).collect::<Vec<_>>(),
            [53, 3000, 5173, 8000]
        );
        assert_eq!(services[0].host, "127.0.0.53");
        assert_eq!(services[2].process, "dev server · PID 12");
        let shared =
            listener(r#"LISTEN 0 128 *:80 *:* users:(("web",pid=11,fd=1),("web",pid=12,fd=2))"#)
                .unwrap();
        assert_eq!(shared.process, "web · PID 11, web · PID 12");
    }
}
