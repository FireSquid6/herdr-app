use browser_surface::{ToHelper, message::NodeAction};
use gpui::{
    A11ySubtreeBuilder,
    accesskit::{Action, Live, Node, NodeId, Rect, Role, Toggled},
};
use serde_json::Value;
use std::collections::HashMap;

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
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
pub struct Tree {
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
        let focused = !self.found_focus
            && raw["properties"].as_array().is_some_and(|props| {
                props
                    .iter()
                    .any(|prop| prop["name"] == "focused" && prop["value"]["value"] == true)
            });
        self.found_focus |= focused;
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
            focused,
            children: Vec::new(),
        };
        for child in children {
            self.append(child, depth + 1, &mut entry.children);
        }
        siblings.push(entry);
    }
}

impl Tree {
    pub fn parse(result: &Value) -> Option<Self> {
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

    pub fn permits(&self, target: Target) -> bool {
        self.actions.get(&target.node).is_some_and(|(backend, actions)| *backend == target.backend && actions.contains(&target.action))
    }

    pub fn request(&self, target: Target) -> Option<ToHelper> {
        let action = match target.action {
            Action::Focus => NodeAction::Focus,
            Action::Click => NodeAction::Press,
            _ => return None,
        };
        self.permits(target).then(|| ToHelper::Act { frame: self.frame.clone(), node: target.backend, action })
    }

    pub fn mount(
        &self,
        builder: &mut A11ySubtreeBuilder<'_>,
        bindings: &mut Vec<(NodeId, Target)>,
    ) {
        for node in &self.roots {
            node.mount(builder, bindings);
        }
    }
}

impl SemanticNode {
    fn mount(
        &self,
        builder: &mut A11ySubtreeBuilder<'_>,
        bindings: &mut Vec<(NodeId, Target)>,
    ) {
        let id = builder.synthetic_node_id(self.id);
        if let Some(backend) = self.backend {
            for action in [Action::Focus, Action::Click] {
                if self.node.supports_action(action) {
                    bindings.push((
                        id,
                        Target {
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
                child.mount(builder, bindings);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page() -> Value {
        let word = |value: &str| json!({ "value": value });
        json!({ "nodes": [
            { "nodeId": "1", "frameId": "F", "role": word("RootWebArea"), "name": word("Shop"), "childIds": ["2", "5"], "backendDOMNodeId": 10 },
            { "nodeId": "2", "ignored": true, "role": word("none"), "childIds": ["3", "4"] },
            { "nodeId": "3", "role": word("button"), "name": word("Buy"), "backendDOMNodeId": 11, "childIds": [],
              "properties": [{ "name": "focusable", "value": { "value": true } }, { "name": "focused", "value": { "value": true } }] },
            { "nodeId": "4", "role": word("button"), "name": word("Sold out"), "backendDOMNodeId": 12, "childIds": [],
              "properties": [{ "name": "disabled", "value": { "value": true } }] },
            { "nodeId": "5", "role": word("heading"), "name": word("Offers"), "backendDOMNodeId": 13, "childIds": ["1"],
              "properties": [{ "name": "level", "value": { "value": 2 } }] }
        ] })
    }

    #[test]
    fn a_page_keeps_its_names_states_and_order() {
        let tree = Tree::parse(&page()).unwrap();
        let [root] = &tree.roots[..] else { panic!("one root") };
        let labels: Vec<_> = root.children.iter().map(|child| (child.node.role(), child.node.label().unwrap().to_owned())).collect();
        assert_eq!(labels, [(Role::Button, "Buy".into()), (Role::Button, "Sold out".into()), (Role::Heading, "Offers".into())]);
        assert!(root.children[0].focused);
        assert!(root.children[1].node.is_disabled());
        assert_eq!(root.children[2].node.level(), Some(2));
    }

    #[test]
    fn only_actions_the_page_offers_are_sent() {
        let tree = Tree::parse(&page()).unwrap();
        let press = |node, backend| tree.request(Target { node, backend, action: Action::Click });
        assert_eq!(press(3, 11), Some(ToHelper::Act { frame: "F".into(), node: 11, action: NodeAction::Press }));
        assert_eq!(press(3, 12), None);
        assert_eq!(press(4, 12), None);
        assert_eq!(press(5, 13), None);
    }

    #[test]
    fn something_that_is_not_a_page_has_no_tree() {
        assert!(Tree::parse(&json!({})).is_none());
        assert!(Tree::parse(&json!({ "nodes": [{ "nodeId": "1", "role": { "value": "button" } }] })).is_none());
    }
}
