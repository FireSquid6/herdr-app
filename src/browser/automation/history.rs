use crate::browser::web_origin;
use gpui::http_client::Url;
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::LazyLock};

const LIMIT: usize = 200;

#[derive(Default)]
pub(in crate::browser) struct History {
    requests: VecDeque<Request>,
    messages: VecDeque<Value>,
    serial: u64,
}

struct Request {
    entry: Value,
    origin: Option<String>,
    readable: bool,
}

fn push<T>(queue: &mut VecDeque<T>, entry: T) {
    if queue.len() == LIMIT {
        queue.pop_front();
    }
    queue.push_back(entry);
}

fn redact(text: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)authorization|bearer|cookie|passw(?:or)?d|secret|token|api[_ -]?key|session|://|[a-z0-9_+/=-]{32,}"
        ).unwrap()
    });
    if SECRET.is_match(text) {
        return "[redacted]".into();
    }
    text.chars().take(1024).collect()
}

fn public_url(raw: &Value) -> String {
    let Some(url) = raw.as_str().and_then(|raw| Url::parse(raw).ok()) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return format!("{}:", url.scheme().chars().take(32).collect::<String>());
    }
    format!(
        "{}{}",
        url.origin().ascii_serialization(),
        redact(url.path())
    )
}

fn console_text(event: &Value) -> String {
    let Some(args) = event["args"].as_array() else {
        let details = &event["exceptionDetails"];
        return details["exception"]["description"]
            .as_str()
            .or_else(|| details["text"].as_str())
            .unwrap_or("Exception")
            .to_owned();
    };
    args.iter()
        .take(16)
        .map(|arg| {
            let value = &arg["value"];
            if value.is_number() || value.is_boolean() {
                return value.to_string();
            }
            value
                .as_str()
                .or_else(|| arg["type"].as_str())
                .unwrap_or("null")
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl History {
    pub(in crate::browser) fn event(&mut self, method: &str, event: Value) {
        match method {
            "Page.frameNavigated" | "Page.navigatedWithinDocument"
                if event["frame"]["parentId"].is_null() =>
            {
                self.messages.clear();

                // The document request precedes the commit.
                self.requests
                    .retain(|request| request.entry["id"] == event["frame"]["loaderId"]);
            }
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" => {
                let level = match event["type"].as_str() {
                    Some("warning") => "warn",
                    Some(kind) => kind,
                    None => "error",
                };
                let text = console_text(&event);
                self.serial += 1;
                push(
                    &mut self.messages,
                    json!({"id":self.serial,"level":level,"text":redact(&text)}),
                );
            }
            "Network.requestWillBeSent" => {
                let request = &event["request"];
                self.requests
                    .retain(|row| row.entry["id"] != event["requestId"]);
                let origin = request["url"].as_str().and_then(|url| web_origin(url).ok());
                let entry = json!({
                    "id": event["requestId"], "url": public_url(&request["url"]),
                    "method": redact(request["method"].as_str().unwrap_or_default()), "failed": false,
                });
                push(
                    &mut self.requests,
                    Request {
                        entry,
                        origin,
                        readable: false,
                    },
                );
            }
            "Network.responseReceived" | "Network.loadingFailed" => {
                let Some(row) = self
                    .requests
                    .iter_mut()
                    .rev()
                    .find(|row| row.entry["id"] == event["requestId"])
                else {
                    return;
                };
                row.readable = event["response"]["url"]
                    .as_str()
                    .and_then(|url| web_origin(url).ok())
                    .is_some_and(|origin| row.origin.as_ref() == Some(&origin));
                let entry = &mut row.entry;
                let status = event["response"]["status"].as_f64();
                if status.is_some() {
                    entry["status"] = event["response"]["status"].clone();
                }
                // Chromium aborts document commits for successful no-content responses.
                let no_content = entry["status"].as_f64() == Some(204.)
                    && (event["canceled"] == true || event["errorText"] == "net::ERR_ABORTED");
                entry["failed"] = json!(
                    (method == "Network.loadingFailed" && !no_content)
                        || status.is_some_and(|code| code >= 400.)
                );
            }
            _ => {}
        }
    }

    pub(super) fn can_read(&self, id: &str, origin: &str) -> bool {
        self.requests.iter().any(|row| {
            row.readable && row.entry["id"] == id && row.origin.as_deref() == Some(origin)
        })
    }
    pub(in crate::browser) fn network(&self, failed: bool) -> Value {
        let entries: Vec<_> = self
            .requests
            .iter()
            .map(|row| &row.entry)
            .filter(|entry| !failed || entry["failed"] == true)
            .collect();
        json!({"entries":entries})
    }
    pub(in crate::browser) fn console(&self, level: Option<&str>) -> Value {
        let entries: Vec<_> = self
            .messages
            .iter()
            .filter(|entry| level.is_none_or(|kind| entry["level"] == kind))
            .collect();
        json!({"entries":entries})
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_content_navigation_aborted_by_chromium_is_not_an_http_failure() {
        let mut log = History::default();
        log.event(
            "Network.requestWillBeSent",
            json!({"requestId":"1","request":{"method":"POST"}}),
        );
        log.event(
            "Network.responseReceived",
            json!({"requestId":"1","response":{"status":204}}),
        );
        log.event(
            "Network.loadingFailed",
            json!({"requestId":"1","canceled":true,"errorText":"net::ERR_ABORTED"}),
        );
        assert_eq!(log.network(true), json!({"entries":[]}));
    }

    #[test]
    fn history_evicts_body_access_and_redacts_credentials() {
        assert_eq!(
            public_url(&json!("https://user:pass@example.org/file?token=bad")),
            "https://example.org/file"
        );
        let mut log = History::default();
        for index in 0..=LIMIT {
            let id = index.to_string();
            let url = "https://example.org/file";
            log.event(
                "Network.requestWillBeSent",
                json!({"requestId":id,"request":{"url":url}}),
            );
            log.event(
                "Network.responseReceived",
                json!({"requestId":id,"response":{"status":200,"url":url}}),
            );
        }
        assert_eq!(
            log.network(false)["entries"].as_array().unwrap().len(),
            LIMIT
        );
        assert!(!log.can_read("0", "https://example.org"));
        assert!(log.can_read("1", "https://example.org"));
    }

    #[test]
    fn diagnostics_filter_and_forget_sensitive_fields() {
        let mut log = History::default();
        log.event("Network.requestWillBeSent",json!({"requestId":"7","request":{"url":"https://example.org/file?secret#secret","method":"GET","headers":{"Cookie":"secret"},"postData":"secret"}}));
        log.event("Network.responseReceived",json!({"requestId":"7","response":{"status":404,"url":"https://example.org/file","headers":{"Authorization":"secret"}}}));
        assert!(log.can_read("7", "https://example.org"));
        assert!(!log.can_read("7", "https://other.org"));
        let failed = log.network(true);
        assert_eq!(failed["entries"][0]["url"], "https://example.org/file");
        assert!(!failed.to_string().contains("secret"));
        log.event(
            "Runtime.consoleAPICalled",
            json!({"type":"warning","args":[{"value":"notice"}]}),
        );
        log.event(
            "Runtime.consoleAPICalled",
            json!({"type":"warning","args":[{"value":"Bearer secret"}]}),
        );
        let warnings = log.console(Some("warn"));
        assert!(warnings.to_string().contains("notice"));
        assert!(!warnings.to_string().contains("secret"));
        log.event("Page.frameNavigated", json!({"frame":{"id":"main"}}));
        assert!(!log.can_read("7", "https://example.org"));
        assert_eq!(log.console(None), json!({"entries":[]}));
        assert_eq!(log.network(false), json!({"entries":[]}));
    }
}
