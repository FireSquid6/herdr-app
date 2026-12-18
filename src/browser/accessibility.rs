//! Local Chromium semantics, published into the app window's AccessKit tree.
use cef::{
    DevToolsMessageObserver, ImplBrowserHost, ImplDevToolsMessageObserver,
    WrapDevToolsMessageObserver, rc::Rc as _, wrap_dev_tools_message_observer,
};
use gpui::{
    A11ySubtreeBuilder,
    accesskit::{Action, Live, Node, NodeId, Rect, Role, Toggled},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::automation::{next_id, submit};

#[cfg(test)]
mod tests;

const REFRESH: Duration = Duration::from_millis(350);
const DEADLINE: Duration = Duration::from_secs(2);
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 4096;
const OBJECT_GROUP: &str = "herdr-local-assistive-technology";

// Only invoke the addressed element's web behavior. This runs in Chromium's
// isolated world, with no Herdr bindings or synthetic user activation.
const ACTIVATE: &str = r#"function () {
    if (this instanceof HTMLElement && this.ownerDocument === document && this.isConnected
        && !this.closest(':disabled,[aria-disabled=true],[inert],input[type=file]')
        && this.checkVisibility({visibilityProperty:true})) {
        HTMLElement.prototype.click.call(this);
    }
}"#;

fn release_objects(host: &cef::BrowserHost) {
    if let Ok(id) = next_id() {
        let _ = submit(
            host,
            id,
            "Runtime.releaseObjectGroup",
            &json!({"objectGroup":OBJECT_GROUP}),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub projection: i32,
    node: i32,
    backend: i32,
    pub action: Action,
}

#[derive(PartialEq)]
struct SemanticNode {
    id: i32,
    node: Node,
    backend: Option<i32>,
    focused: bool,
    children: Vec<SemanticNode>,
}

#[derive(PartialEq)]
pub(super) struct Tree {
    frame: String,
    roots: Vec<SemanticNode>,
    actions: HashMap<i32, (i32, Vec<Action>)>,
}

fn string_id(value: &Value) -> Option<i32> {
    value.as_str()?.parse().ok()
}

fn role(raw: &str, multiline: bool) -> Role {
    match raw {
        "RootWebArea" => Role::RootWebArea,
        "heading" => Role::Heading,
        "StaticText" => Role::Label,
        "link" => Role::Link,
        "button" => Role::Button,
        "checkbox" => Role::CheckBox,
        "radio" => Role::RadioButton,
        "switch" => Role::Switch,
        "textbox" if multiline => Role::MultilineTextInput,
        "textbox" => Role::TextInput,
        "searchbox" => Role::SearchInput,
        "combobox" => Role::ComboBox,
        "slider" => Role::Slider,
        "spinbutton" => Role::SpinButton,
        "progressbar" => Role::ProgressIndicator,
        "list" => Role::List,
        "listitem" => Role::ListItem,
        "listbox" => Role::ListBox,
        "option" => Role::ListBoxOption,
        "img" | "image" => Role::Image,
        "table" => Role::Table,
        "row" => Role::Row,
        "cell" => Role::Cell,
        "columnheader" => Role::ColumnHeader,
        "rowheader" => Role::RowHeader,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "tabpanel" => Role::TabPanel,
        "main" => Role::Main,
        "navigation" => Role::Navigation,
        "article" => Role::Article,
        "banner" => Role::Banner,
        "complementary" => Role::Complementary,
        "contentinfo" => Role::ContentInfo,
        "region" => Role::Region,
        "form" => Role::Form,
        "dialog" => Role::Dialog,
        "alert" => Role::Alert,
        "status" => Role::Status,
        "paragraph" => Role::Paragraph,
        "group" => Role::Group,
        _ => Role::GenericContainer,
    }
}

fn text(value: &Value) -> Option<String> {
    Some(value.as_str()?.chars().take(4096).collect())
}

fn semantic_node(raw: &Value, role_name: &str, backend: Option<i32>) -> Node {
    let properties: HashMap<_, _> = raw["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["name"].as_str()?, &entry["value"]["value"])))
        .collect();
    let prop = |name| properties.get(name).copied().unwrap_or(&Value::Null);
    let yes = |name| prop(name).as_bool() == Some(true);
    let role = match role(role_name, yes("multiline")) {
        Role::GenericContainer if yes("focusable") => Role::Group,
        role => role,
    };
    let mut node = Node::new(role);
    if let Some(label) = text(&raw["name"]["value"]) {
        if role == Role::Label {
            node.set_value(label);
        } else {
            node.set_label(label);
        }
    }
    if let Some(description) = text(&raw["description"]["value"]) {
        node.set_description(description);
    }
    if let Some(value) = text(&raw["value"]["value"]) {
        node.set_value(value);
    }
    if let Some(value) = raw["value"]["value"].as_f64() {
        node.set_numeric_value(value);
    }
    if let Some(value) = prop("valuemin").as_f64() {
        node.set_min_numeric_value(value);
    }
    if let Some(value) = prop("valuemax").as_f64() {
        node.set_max_numeric_value(value);
    }
    if let Some(value) = prop("level").as_u64() {
        node.set_level(value as usize);
    }
    if let Some(value) = prop("selected").as_bool() {
        node.set_selected(value);
    }
    if let Some(value) = prop("expanded").as_bool() {
        node.set_expanded(value);
    }
    if let Some(toggled) = match prop("checked")
        .as_str()
        .or_else(|| prop("pressed").as_str())
    {
        Some("true") => Some(Toggled::True),
        Some("false") => Some(Toggled::False),
        Some("mixed") => Some(Toggled::Mixed),
        _ => None,
    } {
        node.set_toggled(toggled);
    }
    if yes("required") {
        node.set_required();
    }
    if yes("readonly") {
        node.set_read_only();
    }
    if yes("busy") {
        node.set_busy();
    }
    if yes("disabled") {
        node.set_disabled();
    }
    match prop("live").as_str() {
        Some("polite") => node.set_live(Live::Polite),
        Some("assertive") => node.set_live(Live::Assertive),
        _ => {}
    }
    if backend.is_some() && !node.is_disabled() {
        if yes("focusable") {
            node.add_action(Action::Focus);
            // AT-SPI exposes GrabFocus on Component. Empty bounds allow that
            // interface without claiming a hit-testable area for offscreen CEF.
            node.set_bounds(Rect::ZERO);
        }
        if matches!(
            node.role(),
            Role::Button | Role::Link | Role::CheckBox | Role::RadioButton | Role::Switch
        ) {
            node.add_action(Action::Click);
        }
    }
    node
}

struct Parser<'a> {
    remaining: HashMap<i32, &'a Value>,
    actions: HashMap<i32, (i32, Vec<Action>)>,
    found_focus: bool,
}

impl Parser<'_> {
    fn append(&mut self, id: i32, depth: usize, siblings: &mut Vec<SemanticNode>) {
        if depth > MAX_DEPTH {
            return;
        }
        let Some(raw) = self.remaining.remove(&id) else {
            return;
        };
        let role_name = raw["role"]["value"].as_str().unwrap_or_default();
        if matches!(
            role_name,
            "InlineTextBox" | "Iframe" | "IframePresentational"
        ) {
            return;
        }
        let children = raw["childIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(string_id);
        if raw["ignored"].as_bool() == Some(true) {
            for child in children {
                self.append(child, depth + 1, siblings);
            }
            return;
        }
        let backend = raw["backendDOMNodeId"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 0);
        let node = semantic_node(raw, role_name, backend);
        if let Some(backend) = backend {
            let actions: Vec<_> = [Action::Focus, Action::Click]
                .into_iter()
                .filter(|action| node.supports_action(*action))
                .collect();
            if !actions.is_empty() {
                self.actions.insert(id, (backend, actions));
            }
        }
        let mut entry = SemanticNode {
            id,
            node,
            backend,
            focused: false,
            children: Vec::new(),
        };
        for child in children {
            self.append(child, depth + 1, &mut entry.children);
        }
        // Chromium can mark both the document and its focused control.
        entry.focused = !self.found_focus
            && raw["properties"].as_array().is_some_and(|props| {
                props
                    .iter()
                    .any(|prop| prop["name"] == "focused" && prop["value"]["value"] == true)
            });
        self.found_focus |= entry.focused;
        siblings.push(entry);
    }
}

impl Tree {
    fn parse(result: &Value) -> Option<Self> {
        let nodes = result["nodes"].as_array()?;
        if nodes.len() > MAX_NODES {
            return None;
        }
        let root = nodes.first()?;
        if root["role"]["value"] != "RootWebArea" {
            return None;
        }
        let frame = root["frameId"].as_str()?.to_owned();
        let root = string_id(&root["nodeId"])?;
        let mut parser = Parser {
            remaining: nodes
                .iter()
                .filter_map(|node| Some((string_id(&node["nodeId"])?, node)))
                .collect(),
            actions: HashMap::new(),
            found_focus: false,
        };
        let mut roots = Vec::new();
        parser.append(root, 0, &mut roots);
        Some(Self {
            frame,
            roots,
            actions: parser.actions,
        })
    }

    fn permits(&self, projection: i32, target: Target) -> bool {
        projection == target.projection
            && self
                .actions
                .get(&target.node)
                .is_some_and(|(backend, actions)| {
                    *backend == target.backend && actions.contains(&target.action)
                })
    }

    pub(super) fn mount(
        &self,
        projection: i32,
        builder: &mut A11ySubtreeBuilder<'_>,
        bindings: &mut Vec<(NodeId, Target)>,
    ) {
        for node in &self.roots {
            node.mount(projection, builder, bindings);
        }
    }
}

impl SemanticNode {
    fn mount(
        &self,
        projection: i32,
        builder: &mut A11ySubtreeBuilder<'_>,
        bindings: &mut Vec<(NodeId, Target)>,
    ) {
        let id = builder.synthetic_node_id((projection, self.id));
        if let Some(backend) = self.backend {
            for action in [Action::Focus, Action::Click] {
                if self.node.supports_action(action) {
                    bindings.push((
                        id,
                        Target {
                            projection,
                            node: self.id,
                            backend,
                            action,
                        },
                    ));
                }
            }
        }
        builder.with_child(id, self.node.clone(), |builder| {
            if self.focused {
                builder.focus_if_ancestor_focused();
            }
            if matches!(
                self.node.role(),
                Role::TextInput | Role::MultilineTextInput | Role::SearchInput
            ) {
                gpui_base::input::push_unpositioned_accessible_text(
                    self.node.value().unwrap_or(""),
                    builder,
                );
            }
            for child in &self.children {
                child.mount(projection, builder, bindings);
            }
        });
    }
}

fn perform(host: &cef::BrowserHost, object: &str, action: Action) {
    let Ok(id) = next_id() else {
        return;
    };
    let (method, params) = match action {
        Action::Focus => ("DOM.focus", json!({"objectId":object})),
        Action::Click => (
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "returnByValue": true,
                "functionDeclaration": ACTIVATE,
            }),
        ),
        _ => return,
    };
    let _ = submit(host, id, method, &params);
}

#[derive(Default)]
struct Inbox {
    waiting: Option<i32>,
    result: Option<Option<Vec<u8>>>,
    detached: bool,
}

impl Inbox {
    fn record(&mut self, id: i32, success: i32, bytes: Option<&[u8]>) {
        if self.waiting == Some(id) {
            self.waiting = None;
            self.result = Some(
                bytes
                    .filter(|bytes| success == 1 && bytes.len() <= MAX_RESPONSE)
                    .map(<[u8]>::to_vec),
            );
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Listener { inbox: Arc<Mutex<Inbox>> }
    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut cef::Browser>, id: i32,
            success: i32, bytes: Option<&[u8]>) {
            self.inbox.lock().unwrap_or_else(|err| err.into_inner()).record(id, success, bytes);
        }

        fn on_dev_tools_agent_detached(&self, _browser: Option<&mut cef::Browser>) {
            self.inbox.lock().unwrap_or_else(|err| err.into_inner()).detached = true;
        }
    }
}

enum Request {
    Tree,
    World(Target),
    Resolve(Target),
}

pub(super) struct Projection {
    pub id: i32,
    pub epoch: u64,
    pub tree: Option<Rc<Tree>>,
    inbox: Arc<Mutex<Inbox>>,
    pending: Option<(Request, Instant)>,
    refresh: Instant,
    _registration: cef::Registration,
}

impl Projection {
    pub(super) fn new(host: &cef::BrowserHost, epoch: u64, now: Instant) -> Option<Self> {
        let id = next_id().ok()?;
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let mut listener = Listener::new(inbox.clone());
        let registration = host.add_dev_tools_message_observer(Some(&mut listener))?;
        submit(host, id, "Accessibility.enable", &json!({})).ok()?;
        Some(Self {
            id,
            epoch,
            tree: None,
            inbox,
            pending: None,
            refresh: now,
            _registration: registration,
        })
    }

    pub(super) fn retire(self, host: &cef::BrowserHost) {
        if matches!(self.pending, Some((Request::Resolve(_), _))) {
            release_objects(host);
        }
    }

    pub(super) fn detached(&self) -> bool {
        self.inbox
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .detached
    }

    fn single(
        &mut self,
        host: &cef::BrowserHost,
        method: &str,
        params: &Value,
        request: Request,
        now: Instant,
    ) {
        let Ok(id) = next_id() else {
            return;
        };
        {
            let mut inbox = self.inbox.lock().unwrap_or_else(|err| err.into_inner());
            inbox.waiting = Some(id);
            inbox.result = None;
        }
        self.pending = submit(host, id, method, params)
            .ok()
            .map(|_| (request, now + DEADLINE));
    }

    fn permits(&self, target: Target) -> bool {
        !self.detached()
            && self
                .tree
                .as_ref()
                .is_some_and(|tree| tree.permits(self.id, target))
    }

    pub(super) fn act(&mut self, host: &cef::BrowserHost, target: Target, now: Instant) -> bool {
        if !self.permits(target)
            || matches!(
                self.pending,
                Some((Request::World(_) | Request::Resolve(_), _))
            )
        {
            return false;
        }
        let frame = &self.tree.as_ref().unwrap().frame;
        self.single(
            host,
            "Page.createIsolatedWorld",
            &json!({"frameId":frame,"worldName":OBJECT_GROUP}),
            Request::World(target),
            now,
        );
        self.pending.is_some()
    }

    pub(super) fn tick(&mut self, host: &cef::BrowserHost, now: Instant) -> bool {
        let mut changed = false;
        if let Some((request, deadline)) = self.pending.take() {
            let result = self
                .inbox
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .result
                .take();
            if result.is_none() && now < deadline {
                self.pending = Some((request, deadline));
                return false;
            }
            let result = result
                .filter(|_| now < deadline)
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or_default();
            match request {
                Request::Tree => {
                    let tree = Tree::parse(&result).map(Rc::new);
                    changed = self.tree != tree;
                    if changed {
                        self.tree = tree;
                    }
                }
                Request::World(target) if self.permits(target) => {
                    if let Some(context) = result["executionContextId"].as_i64() {
                        let params = json!({
                            "backendNodeId": target.backend,
                            "executionContextId": context,
                            "objectGroup": OBJECT_GROUP,
                        });
                        self.single(
                            host,
                            "DOM.resolveNode",
                            &params,
                            Request::Resolve(target),
                            now,
                        );
                    }
                }
                Request::Resolve(target) => {
                    if self.permits(target)
                        && let Some(object) = result["object"]["objectId"].as_str()
                    {
                        perform(host, object, target.action);
                        self.refresh = now;
                    }
                    release_objects(host);
                }
                _ => {}
            }
        }
        // shortcut: bounded main-document refresh, until incremental AX events can safely reconcile subtree replacement.
        if self.pending.is_none() && now >= self.refresh {
            self.refresh = now + REFRESH;
            self.single(
                host,
                "Accessibility.getFullAXTree",
                &json!({"depth":MAX_DEPTH}),
                Request::Tree,
                now,
            );
        }
        changed
    }
}
