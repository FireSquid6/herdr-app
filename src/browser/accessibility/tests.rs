use super::*;

fn browser_tree() -> Value {
    json!({"nodes":[
        {"nodeId":"1","frameId":"frame","role":{"value":"RootWebArea"},"childIds":["2","4","5","9","12"],"name":{"value":"AX fixture"},
         "properties":[{"name":"focused","value":{"value":true}}]},
        {"nodeId":"2","ignored":true,"childIds":["3"]},
        {"nodeId":"3","role":{"value":"heading"},"childIds":["1","15"],"name":{"value":"Form controls"},
         "properties":[{"name":"level","value":{"value":2}}]},
        {"nodeId":"4","backendDOMNodeId":44,"role":{"value":"checkbox"},"name":{"value":"Notifications"},
         "properties":[{"name":"focusable","value":{"value":true}},{"name":"checked","value":{"value":"mixed"}}]},
        {"nodeId":"5","backendDOMNodeId":55,"role":{"value":"textbox"},"name":{"value":"Nickname"},"value":{"value":"Aster"},
         "properties":[{"name":"focusable","value":{"value":true}},{"name":"focused","value":{"value":true}},{"name":"required","value":{"value":true}}]},
        {"nodeId":"9","backendDOMNodeId":99,"role":{"value":"button"},"name":{"value":"Unavailable"},
         "properties":[{"name":"disabled","value":{"value":true}},{"name":"focusable","value":{"value":true}}]},
        {"nodeId":"12","role":{"value":"Iframe"},"childIds":["13"]},
        {"nodeId":"13","backendDOMNodeId":133,"role":{"value":"button"}},
        {"nodeId":"14","backendDOMNodeId":144,"role":{"value":"button"}},
        {"nodeId":"15","role":{"value":"StaticText"},"name":{"value":"Form controls"}}
    ]})
}

#[test]
fn projects_hierarchy_names_values_focus_and_state() {
    let tree = Tree::parse(&browser_tree()).unwrap();
    let root = &tree.roots[0];
    assert_eq!(root.node.role(), Role::RootWebArea);
    assert_eq!(root.node.label(), Some("AX fixture"));
    assert!(
        !root.focused,
        "prefer the focused control over its document"
    );
    let [heading, checkbox, input, disabled] = root.children.as_slice() else {
        panic!("expected four reachable main-document nodes");
    };
    assert_eq!(heading.node.role(), Role::Heading);
    assert_eq!(heading.node.level(), Some(2));
    assert_eq!(heading.children.len(), 1, "cyclic reference is discarded");
    let text = &heading.children[0].node;
    assert_eq!(text.role(), Role::Label);
    assert_eq!(text.value(), Some("Form controls"));
    assert_eq!(checkbox.node.toggled(), Some(Toggled::Mixed));
    assert_eq!(input.node.label(), Some("Nickname"));
    assert_eq!(input.node.value(), Some("Aster"));
    assert!(input.node.is_required() && input.focused);
    assert!(disabled.node.is_disabled());
}

#[test]
fn permits_only_live_supported_actions_on_matching_projection_and_dom_owner() {
    let tree = Tree::parse(&browser_tree()).unwrap();
    let click = Target {
        projection: 7,
        node: 4,
        backend: 44,
        action: Action::Click,
    };
    assert!(tree.permits(7, click));
    assert!(tree.permits(
        7,
        Target {
            action: Action::Focus,
            ..click
        }
    ));
    assert!(!tree.permits(8, click), "stale projection");
    assert!(
        !tree.permits(
            7,
            Target {
                backend: 45,
                ..click
            }
        ),
        "replaced node"
    );
    assert!(
        !tree.permits(
            7,
            Target {
                node: 9,
                backend: 99,
                ..click
            }
        ),
        "disabled"
    );
    assert!(
        !tree.permits(
            7,
            Target {
                node: 13,
                backend: 133,
                ..click
            }
        ),
        "iframe"
    );
    assert!(
        !tree.permits(
            7,
            Target {
                node: 14,
                backend: 144,
                ..click
            }
        ),
        "detached"
    );
    assert!(!tree.permits(
        7,
        Target {
            action: Action::SetValue,
            ..click
        }
    ));
}

#[test]
fn ignores_obsolete_and_unrelated_results_and_bounds_the_response() {
    let mut inbox = Inbox {
        waiting: Some(42),
        ..Inbox::default()
    };
    inbox.record(41, 1, Some(b"obsolete"));
    assert!(inbox.result.is_none());
    inbox.record(42, 1, Some(&vec![b' '; MAX_RESPONSE + 1]));
    assert_eq!(inbox.result.take(), Some(None));
    inbox.record(42, 1, Some(b"late"));
    assert!(inbox.result.is_none());
}
