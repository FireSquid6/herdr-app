//! The socket names a pane and inner tab explicitly. No fallback to focus.
use super::*;
use anyhow::{Context as _, ensure};
use std::sync::mpsc::Sender;

impl AppWindow {
    pub(super) fn browser_agent(
        &mut self,
        request: Value,
        reply: Sender<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let op = request["op"]
            .as_str()
            .context("Missing browser operation")?;
        ensure!(
            request.to_string().len() <= 192 * 1024,
            "Browser command too large"
        );
        self.discard_stale_browsers(window, cx);
        if op == "ls" {
            let tabs: Vec<_> = self
                .browsers
                .values()
                .flat_map(|slot| slot.view.read(cx).agent_tabs())
                .collect();
            let _ = reply.send(json!({"tabs":tabs}));
            return Ok(());
        }
        if op == "open" {
            let url = request["url"].as_str().context("Missing URL")?;
            crate::browser::web_origin(url)?;
            let mut args =
                json!({"url":url,"profile":request["profile"].as_str().unwrap_or("ephemeral")});
            for key in ["place", "space", "pane"] {
                if let Some(value) = request.get(key) {
                    args[key] = value.clone();
                }
            }
            let mut result = self.run_as("browser.new", args, false, window, cx);
            if result["pane"].is_string() {
                result["tab"] = json!("initial");
            }
            let _ = reply.send(result);
            return Ok(());
        }
        let pane = request["pane"]
            .as_str()
            .context("Specify --pane and --tab")?;
        let tab = request["tab"].as_str().context("Missing tab")?;
        let view = self
            .reconcile_browser_selection(pane, window, cx)
            .context("No live browser at this pane")?;
        if matches!(op, "close" | "tab.new") {
            view.read(cx).agent_authorize(&request)?;
            let (name, args) = if op == "close" {
                ("browser.tab.close", json!({"pane":pane,"tab":tab}))
            } else {
                (
                    "browser.tab.new",
                    json!({"pane":pane,"url":request["url"].as_str().unwrap_or("about:blank")}),
                )
            };
            let _ = reply.send(self.run_as(name, args, false, window, cx));
            return Ok(());
        }
        view.update(cx, |view, cx| view.agent_request(request, reply, cx))
    }
}
