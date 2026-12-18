//! Fixed, read-only protocol operations for the native inspector. No command or
//! result packet crosses into the mod VM or external IPC.
use super::automation::{Diagnostics, history::History, next_id, send, submit};
use anyhow::{Context as _, Result};
use cef::{rc::Rc as _, *};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_MESSAGE: usize = 512 * 1024;
const MAX_NODES: usize = 200;
const DOM_DEPTH: usize = 8;
const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Query {
    Elements,
    Style(i32),
}

struct Pending {
    id: i32,
    query: Query,
    deadline: Instant,
    result: Option<Result<Value>>,
}

#[derive(Default)]
struct Mailbox {
    pending: Option<Pending>,
    invalidated: bool,
    detached: bool,
    history: History,
    history_dirty: bool,
}

impl Mailbox {
    fn record(&mut self, id: i32, success: bool, payload: &[u8]) {
        let Some(pending) = self.pending.as_mut().filter(|pending| pending.id == id) else {
            return;
        };
        pending.result = Some(if !success || payload.len() > MAX_MESSAGE {
            Err(anyhow::anyhow!(
                "Inspector response failed or was too large"
            ))
        } else {
            serde_json::from_slice(payload).context("Invalid inspector response")
        });
    }

    fn event(&mut self, method: &str, payload: &[u8]) {
        if method == "DOM.documentUpdated" {
            self.invalidated = true;
            self.pending = None;
            return;
        }
        if payload.len() > MAX_MESSAGE
            || !matches!(
                method,
                "Runtime.consoleAPICalled"
                    | "Runtime.exceptionThrown"
                    | "Network.requestWillBeSent"
                    | "Network.responseReceived"
                    | "Network.loadingFailed"
            )
        {
            return;
        }
        if let Ok(event) = serde_json::from_slice(payload) {
            self.history.event(method, event);
            self.history_dirty = true;
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Observer { browser: i32, mailbox: Arc<Mutex<Mailbox>> }
    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, browser: Option<&mut Browser>, id: i32,
            success: i32, result: Option<&[u8]>) {
            if browser.is_some_and(|browser| browser.identifier() == self.browser)
                && let Ok(mut mailbox) = self.mailbox.lock() {
                mailbox.record(id, success == 1, result.unwrap_or_default());
            }
        }
        fn on_dev_tools_event(&self, browser: Option<&mut Browser>, method: Option<&CefString>,
            params: Option<&[u8]>) {
            if !browser.is_some_and(|browser| browser.identifier() == self.browser) { return; }
            let (Some(method), Some(params)) = (method, params) else { return };
            if let Ok(mut mailbox) = self.mailbox.lock() {
                mailbox.event(&method.to_string(), params);
            }
        }
        fn on_dev_tools_agent_detached(&self, browser: Option<&mut Browser>) {
            if browser.is_some_and(|browser| browser.identifier() == self.browser)
                && let Ok(mut mailbox) = self.mailbox.lock() {
                *mailbox = Mailbox { detached: true, ..Default::default() };
            }
        }
    }
}

pub(super) struct Node {
    pub id: i32,
    pub depth: usize,
    pub label: String,
}

fn nodes(root: &Value, depth: usize, rows: &mut Vec<Node>) {
    if rows.len() >= MAX_NODES || depth > DOM_DEPTH {
        return;
    }
    if root["nodeType"] == 1
        && let Some(id) = root["nodeId"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
    {
        let mut label: String = root["localName"]
            .as_str()
            .unwrap_or("element")
            .chars()
            .take(40)
            .collect();
        if let Some(attributes) = root["attributes"].as_array() {
            for pair in attributes.chunks_exact(2) {
                if matches!(pair[0].as_str(), Some("id" | "class" | "data-inspection")) {
                    label.push_str(&format!(
                        " {}=\"{}\"",
                        pair[0].as_str().unwrap_or_default(),
                        pair[1]
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .take(60)
                            .collect::<String>()
                    ));
                }
                if label.len() >= 160 {
                    break;
                }
            }
        }
        rows.push(Node {
            id,
            depth,
            label: format!("<{label}>"),
        });
    }
    if let Some(children) = root["children"].as_array() {
        for child in children {
            if rows.len() >= MAX_NODES {
                break;
            }
            nodes(child, depth + 1, rows);
        }
    }
}

fn styles(result: &Value) -> Vec<String> {
    result["computedStyle"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry["name"].as_str()?;
            if !matches!(
                name,
                "display"
                    | "position"
                    | "width"
                    | "height"
                    | "color"
                    | "background-color"
                    | "font-size"
                    | "font-family"
                    | "margin-top"
                    | "padding-top"
            ) {
                return None;
            }
            let value: String = entry["value"].as_str()?.chars().take(160).collect();
            Some(format!("{name}: {value}"))
        })
        .collect()
}

pub(super) struct Inspector {
    host: BrowserHost,
    _diagnostics: Diagnostics,
    _registration: Registration,
    mailbox: Arc<Mutex<Mailbox>>,
    pub nodes: Vec<Node>,
    pub selected: Option<i32>,
    pub styles: Vec<String>,
    pub status: String,
}

impl Inspector {
    pub fn new(browser: &Browser) -> Result<Self> {
        let host = browser.host().context("Missing local browser host")?;
        let mailbox = Arc::new(Mutex::new(Mailbox::default()));
        let mut observer = Observer::new(browser.identifier(), mailbox.clone());
        let registration = host
            .add_dev_tools_message_observer(Some(&mut observer))
            .context("Could not observe browser")?;
        let diagnostics = Diagnostics::enable(&host)?;
        let inspector = Self {
            host,
            _diagnostics: diagnostics,
            _registration: registration,
            mailbox,
            nodes: Vec::new(),
            selected: None,
            styles: Vec::new(),
            status: String::new(),
        };
        send(&inspector.host, "DOM.enable", &json!({}))?;
        send(&inspector.host, "CSS.enable", &json!({}))?;
        Ok(inspector)
    }

    fn start(&mut self, query: Query) {
        self.status = "Reading live page…".into();
        if let Err(error) = self.submit(query) {
            if let Ok(mut mailbox) = self.mailbox.lock() {
                mailbox.pending = None;
            }
            self.status = error.to_string();
        }
    }

    fn submit(&self, query: Query) -> Result<()> {
        let id = next_id()?;
        {
            let mut mailbox = self
                .mailbox
                .lock()
                .map_err(|_| anyhow::anyhow!("Inspection unavailable"))?;
            anyhow::ensure!(
                !mailbox.detached,
                "Inspection disconnected. Close and reopen DevTools."
            );
            mailbox.invalidated = false;
            mailbox.pending = Some(Pending {
                id,
                query,
                deadline: Instant::now() + DEADLINE,
                result: None,
            });
        }
        let (method, params) = match query {
            Query::Elements => ("DOM.getDocument", json!({"depth":DOM_DEPTH})),
            Query::Style(id) => ("CSS.getComputedStyleForNode", json!({"nodeId":id})),
        };
        submit(&self.host, id, method, &params)
    }

    pub fn refresh(&mut self) {
        self.nodes.clear();
        self.selected = None;
        self.styles.clear();
        self.start(Query::Elements);
    }

    pub fn select(&mut self, id: i32) {
        if !self.nodes.iter().any(|node| node.id == id) {
            return;
        }
        self.selected = Some(id);
        self.styles.clear();
        self.start(Query::Style(id));
    }

    pub fn update(&mut self, now: Instant) -> bool {
        let Ok(mut mailbox) = self.mailbox.lock() else {
            return false;
        };
        if std::mem::take(&mut mailbox.invalidated)
            || mailbox.detached && self.status != "Inspection disconnected."
        {
            self.nodes.clear();
            self.selected = None;
            self.styles.clear();
            self.status = if mailbox.detached {
                "Inspection disconnected."
            } else {
                "Document changed. Refresh Elements."
            }
            .into();
            return true;
        }
        let dirty = std::mem::take(&mut mailbox.history_dirty);
        let Some(pending) = mailbox.pending.as_mut() else {
            return dirty;
        };
        let result = pending.result.take().or_else(|| {
            (now >= pending.deadline)
                .then(|| Err(anyhow::anyhow!("Inspection timed out. Try Refresh.")))
        });
        let Some(result) = result else { return dirty };
        let query = pending.query;
        mailbox.pending = None;
        drop(mailbox);
        self.status.clear();
        match (query, result) {
            (Query::Elements, Ok(value)) => nodes(&value["root"], 0, &mut self.nodes),
            (Query::Style(id), Ok(value)) if self.selected == Some(id) => {
                self.styles = styles(&value)
            }
            (_, Err(error)) => self.status = error.to_string(),
            _ => {}
        }
        true
    }

    pub fn diagnostics(&self, network: bool) -> Vec<String> {
        let Ok(mailbox) = self.mailbox.lock() else {
            return Vec::new();
        };
        let history = if network {
            mailbox.history.network(false)
        } else {
            mailbox.history.console(None)
        };
        history["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| {
                let text = |field: &str| entry[field].as_str().unwrap_or_default();
                if network {
                    let status = entry["status"]
                        .as_u64()
                        .map_or_else(|| "—".into(), |status| status.to_string());
                    format!(
                        "{} {status} {}{}",
                        text("method"),
                        text("url"),
                        if entry["failed"] == true {
                            " (failed)"
                        } else {
                            ""
                        }
                    )
                } else {
                    format!("{}: {}", text("level"), text("text"))
                }
            })
            .collect()
    }
}

impl Drop for Inspector {
    fn drop(&mut self) {
        let _ = send(&self.host, "CSS.disable", &json!({}));
        let _ = send(&self.host, "DOM.disable", &json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::{Mailbox, Pending, Query, json, nodes, styles};
    use std::time::Instant;

    #[test]
    fn devtools_matches_only_the_pending_reply_and_invalidation_discards_it() {
        let mut mailbox = Mailbox {
            pending: Some(Pending {
                id: 42,
                query: Query::Elements,
                deadline: Instant::now(),
                result: None,
            }),
            ..Default::default()
        };
        mailbox.record(41, true, b"{}");
        assert!(mailbox.pending.as_ref().unwrap().result.is_none());
        mailbox.record(42, true, br#"{"root":{}}"#);
        assert!(
            mailbox
                .pending
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .is_ok()
        );
        mailbox.event("DOM.documentUpdated", b"{}");
        assert!(mailbox.pending.is_none());
        assert!(mailbox.invalidated);
    }

    #[test]
    fn devtools_projects_elements_and_computed_styles_as_plain_text() {
        let dom = json!({"children":[{"nodeType":1,"nodeId":13,"localName":"h1","attributes":["id","fixture","onclick","script"]}]});
        let mut rows = Vec::new();
        nodes(&dom, 0, &mut rows);
        assert_eq!(
            (rows[0].id, rows[0].label.as_str()),
            (13, "<h1 id=\"fixture\">")
        );
        let computed = json!({"computedStyle":[{"name":"color","value":"green"},{"name":"--private","value":"hidden"}]});
        assert_eq!(styles(&computed), ["color: green"]);
    }
}
