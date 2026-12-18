//! Persisted browser-tab identity, independent of native pages and workspace tabs.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserTabs {
    #[serde(default, alias = "tabs")]
    pub items: Vec<BrowserTab>,
    #[serde(default)]
    pub selected: String,
    /// Never restore an isolated pane into the workspace cookie jar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserTab {
    pub id: String,
    pub url: String,
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[derive(Default)]
pub struct ClosedUrls(std::collections::VecDeque<String>);

#[cfg(all(feature = "browser", target_os = "linux"))]
impl ClosedUrls {
    const LIMIT: usize = 20;

    pub fn record(&mut self, url: &str) {
        if crate::browser::web_origin(url).is_ok() {
            self.0.push_front(url.into());
            self.0.truncate(Self::LIMIT);
        }
    }

    pub fn latest(&self) -> Option<&str> {
        self.0.front().map(String::as_str)
    }

    pub fn consume(&mut self) {
        self.0.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(feature = "browser", target_os = "linux"))]
    #[test]
    fn closed_urls_accept_only_web_urls_and_keep_recent_entries_in_order() {
        let mut urls = ClosedUrls::default();
        for index in 0..25 {
            urls.record(&format!("https://example.test/{index}"));
        }
        for url in ["about:blank", "file:///tmp/private", "https://user:pass@example.test", "https://"] {
            urls.record(url);
        }
        for index in (5..25).rev() {
            let expected = format!("https://example.test/{index}");
            assert_eq!(urls.latest(), Some(expected.as_str()));
            urls.consume();
        }
        assert_eq!(urls.latest(), None);
    }

    #[test]
    fn malformed_restored_ids_cannot_alias_live_pages() {
        let mut tabs = BrowserTabs { items: vec![
            BrowserTab { id: "".into(), url: "https://empty.test".into() },
            BrowserTab { id: "a".into(), url: "https://first.test".into() },
            BrowserTab { id: "a".into(), url: "https://duplicate.test".into() },
        ], selected: "missing".into(), ..Default::default() };
        tabs.ensure("https://fallback.test");
        assert_eq!(tabs.items.len(), 1);
        assert_eq!(tabs.selected, "a");
        assert_eq!(tabs.url(), Some("https://first.test"));
    }
    #[test]
    fn isolated_storage_survives_layout_restore_without_changing_legacy_profiles() {
        let mut tabs = BrowserTabs::default();
        tabs.ensure("https://example.org");
        assert!(serde_json::to_value(&tabs).unwrap().get("ephemeral").is_none());
        tabs.ephemeral = true;
        let restored: BrowserTabs = serde_json::from_value(serde_json::to_value(&tabs).unwrap()).unwrap();
        assert!(restored.ephemeral);
    }
    #[test]
    fn legacy_migration_and_close_preserve_selection_and_order() {
        let mut tabs = BrowserTabs::default();
        tabs.ensure("https://old.test");
        let first = tabs.selected.clone();
        tabs.insert("second".into(), "https://second.test".into());
        tabs.insert("third".into(), "https://third.test".into());
        assert!(tabs.move_to("third", 0));
        assert_eq!(tabs.items[0].id, "third");
        assert!(tabs.close("third"));
        assert_eq!(tabs.selected, first);
        let restored: BrowserTabs = serde_json::from_str(&serde_json::to_string(&tabs).unwrap()).unwrap();
        assert_eq!(restored, tabs);
        assert!(!tabs.select("missing"));
        assert!(!tabs.close("missing"));
    }
}

impl BrowserTabs {
    pub fn is_empty(&self) -> bool { self.items.is_empty() }

    /// The former core-owned slot stored a v1 catalog or a single URL in mod props.
    pub fn from_slot(props: &serde_json::Value) -> Self {
        let mut tabs: Self = match props.get("browser") {
            Some(group) if group["version"] == 1 => serde_json::from_value(group.clone()).unwrap_or_default(),
            Some(_) => return Self::default(),
            None => serde_json::from_value(props["tabs"].clone()).unwrap_or_default(),
        };
        tabs.ensure(props["url"].as_str().unwrap_or("about:blank"));
        for tab in &mut tabs.items {
            // A saved URL must never become a search query.
            if !tab.url.starts_with("https://") && !tab.url.starts_with("http://") {
                tab.url = "about:blank".into();
            }
        }
        tabs
    }
    /// Old URL-only documents become one stable tab on first ownership.
    pub fn ensure(&mut self, url: &str) {
        let mut seen = std::collections::HashSet::new();
        self.items.retain(|tab| !tab.id.is_empty() && seen.insert(tab.id.clone()));
        if self.items.is_empty() {
            self.insert("initial".into(), url.into());
        }
        if !self.items.iter().any(|t| t.id == self.selected) {
            self.selected = self.items[0].id.clone();
        }
    }
    pub fn insert(&mut self, id: String, url: String) {
        self.selected = id.clone();
        self.items.push(BrowserTab { id, url });
    }
    pub fn select(&mut self, id: &str) -> bool {
        if !self.items.iter().any(|t| t.id == id) { return false; }
        self.selected = id.into();
        true
    }
    pub fn move_to(&mut self, id: &str, index: usize) -> bool {
        let Some(from) = self.items.iter().position(|t| t.id == id) else { return false };
        let tab = self.items.remove(from);
        self.items.insert(index.min(self.items.len()), tab);
        true
    }
    pub fn close(&mut self, id: &str) -> bool {
        self.remove(id).is_some()
    }
    pub fn remove(&mut self, id: &str) -> Option<BrowserTab> {
        let index = self.items.iter().position(|t| t.id == id)?;
        let tab = self.items.remove(index);
        if self.selected == id {
            self.selected = self.items.get(index.min(self.items.len().saturating_sub(1))).map(|t| t.id.clone()).unwrap_or_default();
        }
        Some(tab)
    }
    pub fn url(&self) -> Option<&str> {
        self.items.iter().find(|t| t.id == self.selected).map(|t| t.url.as_str())
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use crate::layout::Content;
    #[test]
    fn core_slot_restores_tab_order_and_selection_without_searching_invalid_urls() {
        let node: crate::layout::Node = serde_json::from_value(serde_json::json!({
            "id":"web", "type":"block", "content":{"mod":"herdr-native-browser", "props":{
                "browser":{"version":1, "selected":"b", "tabs":[
                    {"id":"a", "url":"file:///private"}, {"id":"b", "url":"https://saved.test/"}
                ]}
            }}
        })).unwrap();
        let Some(Content::Browser { url, tabs }) = node.content() else { panic!() };
        assert_eq!(url, "https://saved.test/");
        assert_eq!(tabs.selected, "b");
        assert_eq!(tabs.items[0].url, "about:blank");
        assert_eq!(tabs.items[1].id, "b");
    }

    #[test]
    fn url_only_documents_roundtrip_without_losing_legacy_field() {
        let mut old: Content = serde_json::from_str(r#"{"url":"https://saved.test/form?q=one"}"#).unwrap();
        let Content::Browser { url, tabs } = &mut old else { panic!() };
        assert!(tabs.is_empty());
        tabs.ensure(url);
        let id = tabs.selected.clone();
        let saved = serde_json::to_value(&old).unwrap();
        assert_eq!(saved["url"], "https://saved.test/form?q=one");
        let Content::Browser { url, mut tabs } = serde_json::from_value(saved).unwrap() else { panic!() };
        tabs.ensure(&url);
        assert_eq!(tabs.selected, id);
        assert_eq!(tabs.items[0].url, url);
    }
    #[test]
    fn closing_nonselected_keeps_selection_and_last_is_empty() {
        let mut tabs = BrowserTabs::default();
        tabs.ensure("https://one.test");
        tabs.insert("two".into(), "https://two.test".into());
        assert!(tabs.close("initial"));
        assert_eq!(tabs.selected, "two");
        assert!(tabs.close("two"));
        assert!(tabs.is_empty());
        assert!(tabs.url().is_none());
    }
}
