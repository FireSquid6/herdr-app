// Review regressions: restored remote pages never initialize CEF in fake GPUI.
use serde_json::json;

const REVIEW_CHROME: &str = r#"
import { View, div } from 'gpui-kit';
import { Input, InputState } from 'gpui-base';
import { BrowserPage } from 'herdr-browser';
import { props, nextCommand, setShared } from 'herdr';
export default class extends View {
  init(_props, cx) {
    this.input = InputState.new({value: 'https://example.com'});
    this.input.on('submit', () => setShared('review.address', this.input.value()));
    cx.spawn(async () => {
      for (;;) if (await nextCommand() === 'focus_address') {
        this.input.focus();
        this.input.set_selected_range({ start: 0, end: this.input.value().length });
      }
    });
  }
  render() { return div().size_full().flex().flex_col()
    .child(Input.new(this.input).h(40).w_full())
    .child(div().flex_1().child(BrowserPage(props().pane))); }
}
"#;

fn review_browser_window(cx: &mut TestAppContext) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    cx.update(gpui_base::init);
    std::fs::create_dir_all(crate::mods::app_dir()).unwrap();
    std::fs::write(crate::settings::path(), r#"{"browser_chrome":"review-chrome"}"#).unwrap();
    let (view, cx) = open_window(cx, "review-chrome", REVIEW_CHROME, json!({
        "id":"main", "type":"block", "content":{"tab":"active"}
    }));
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("s", "Restored remote", "", super::Tab::with_pane("tab", "Browser", super::Node::block("page", super::Content::Browser { url: "https://example.com".into(), tabs: Default::default() })));
        this.model.space_mut("s").unwrap().machine = Some("remote".into());
        this.model.split_with("page", super::Axis::Row, super::Node::block("term", super::Content::Terminal { terminal: "remote/t1".into() }));
        this.model.focus_pane("term");
        this.sync(window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    (view, cx)
}

#[test]
fn settings_reload_reconciles_existing_browser_chrome() {
    in_own_process("browser_chrome_settings_reload");
}

#[gpui::test]
fn browser_chrome_settings_reload(cx: &mut TestAppContext) {
    if !running_alone("browser_chrome_settings_reload") { return; }
    let (view, cx) = review_browser_window(cx);
    // A second tab has already been shown, then hidden: its copy is owned too.
    view.update_in(cx, |this, window, cx| {
        this.model.add_tab("s", super::Tab::with_pane("hidden", "Hidden", super::Node::block("hidden-page", super::Content::Browser { url: "https://example.org".into(), tabs: Default::default() })));
        this.model.select_tab("hidden");
        this.sync(window, cx);
        this.model.select_tab("tab");
        this.sync(window, cx);
        assert_eq!(this.copies["page#browser"].inst.name, "review-chrome");
        assert!(this.copies["hidden-page#browser"].root.is_some());
    });
    for name in ["missing-chrome", "review-chrome"] {
        std::fs::write(crate::settings::path(), json!({"browser_chrome":name}).to_string()).unwrap();
        view.update_in(cx, |this, window, cx| {
            // Avoid filesystem timestamp granularity; still exercise the real reload path.
            this.watched.settings = None;
            this.reload_config(window, cx);
            let copy = &this.copies["page#browser"];
            assert_eq!(copy.inst.name, name, "reload must not wait for a tab switch");
            assert_eq!(copy.root.is_some(), name == "review-chrome");
            assert!(!this.copies.contains_key("hidden-page#browser"), "stale hidden copies must be retired without starting hidden replacements");
            assert_eq!(this.model.active_space().unwrap().active_tab().unwrap().id, "tab");
        });
        cx.run_until_parked();
    }
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn native_browser_chrome_keeps_selected_mod_keys_and_explicit_precedence() {
    in_own_process("browser_chrome_mod_keys");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_chrome_mod_keys(cx: &mut TestAppContext) {
    if !running_alone("browser_chrome_mod_keys") { return; }
    let (view, cx) = review_browser_window(cx);
    std::fs::write(crate::keys::path(), json!({
        "mod:review-chrome": {"ctrl-shift-y":"pane.zoom", "ctrl-shift-g":"pane.close", "ctrl-shift-l":"pane.close"},
        "global": {"ctrl-shift-g":"pane.zoom"},
        "layout:test": {"ctrl-shift-l":"pane.zoom"}
    }).to_string()).unwrap();
    view.update_in(cx, |this, window, cx| {
        this.watched.keys = None;
        this.reload_config(window, cx);
        // A stale/unvalidated selection must not relabel the copy actually mounted.
        this.person.browser_chrome = "not-loaded".into();
        cx.notify();
    });
    cx.run_until_parked();
    view.update(cx, |this, _| this.person.browser_chrome = "review-chrome".into());
    let bounds = view.update(cx, |this, _| this.bounds.borrow()["page"]);
    // Focus the ordinary Input inside the mod mounted by BrowserPane (native
    // feature) or render_slot (feature off). No page process is needed.
    cx.simulate_click(point(bounds.left() + px(20.), bounds.top() + px(20.)), Default::default());
    cx.run_until_parked();
    for (key, zoomed) in [("ctrl-shift-y", true), ("ctrl-shift-g", false), ("ctrl-shift-l", true)] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        view.update(cx, |this, _| {
            let tab = this.model.tab_of("page").expect("explicit shortcuts must not run the mod's pane.close");
            assert_eq!(tab.zoomed.as_deref(), zoomed.then_some("page"), "{key}");
            assert!(tab.root.find("term").is_some());
        });
    }
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_bindings_follow_keyboard_focus_and_reload() {
    in_own_process("browser_shortcut_focus");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_shortcut_focus(cx: &mut TestAppContext) {
    if !running_alone("browser_shortcut_focus") { return; }
    let (view, cx) = review_browser_window(cx);
    // GPUI's clock stays parked before the first CEF tick.
    view.update_in(cx, |this, window, cx| {
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry("".into()).or_default().available = true;
        this.sync(window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let page = view.update(cx, |this, _| this.bounds.borrow()["page"].center());
    cx.simulate_click(page, Default::default());
    cx.run_until_parked();

    let state = || crate::browser_chrome::state("page");
    cx.simulate_keystrokes("ctrl-t");
    assert_eq!(state()["tabs"].as_array().unwrap().len(), 2);
    let second = state()["active_tab"].clone();
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(state()["active_tab"], "initial");
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(state()["active_tab"], second);

    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_keystrokes("a b backspace c enter");
    assert_eq!(crate::mods::shared("review.address"), Some(json!("ac")));
    // Keyboard focus still belongs to the address field during a model selection change.
    view.update(cx, |this, _| { this.model.focus_pane("term"); });
    cx.simulate_keystrokes("ctrl-w");
    assert_eq!(state()["active_tab"], "initial");

    std::fs::write(crate::keys::path(), json!({
        "browser": {
            "ctrl-y": {"command":"browser.tab.new", "args":{"pane":"page"}},
            "ctrl-tab":"browser.tab.close"
        },
        "global": {"ctrl-tab":"browser.tab.next"}
    }).to_string()).unwrap();
    view.update_in(cx, |this, window, cx| {
        this.watched.keys = None;
        this.reload_config(window, cx);
    });
    cx.simulate_click(page, Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-t");
    assert_eq!(state()["tabs"].as_array().unwrap().len(), 1);
    cx.simulate_keystrokes("ctrl-y");
    assert_ne!(state()["active_tab"], "initial");
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(state()["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(state()["active_tab"], "initial");

    view.update_in(cx, |this, window, cx| this.terms["term"].focus.focus(window, cx));
    cx.run_until_parked();
    view.update_in(cx, |this, window, _| assert!(this.terms["term"].focus.is_focused(window)));
    cx.simulate_keystrokes("ctrl-y");
    assert_eq!(state()["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(state()["active_tab"], "initial");
}

#[test]
fn clicking_browser_fallbacks_targets_the_real_pane() {
    in_own_process("browser_fallback_selection");
}

#[gpui::test]
fn browser_fallback_selection(cx: &mut TestAppContext) {
    if !running_alone("browser_fallback_selection") { return; }
    let (view, cx) = review_browser_window(cx);
    // Normal remote/feature-off view, failed mod, and absent copy placeholder.
    for branch in ["chrome", "error", "absent"] {
        view.update_in(cx, |this, window, cx| {
            this.model.focus_pane("term");
            this.sync(window, cx);
            if branch == "error" {
                let copy = this.copies.get_mut("page#browser").unwrap();
                copy.root = None;
                copy.error = Some("invalid chrome fixture".into());
            } else if branch == "absent" {
                this.remove_copy("page#browser", window, cx);
                #[cfg(all(feature = "browser", target_os = "linux"))]
                {
                    if let Some(slot) = this.browsers.remove("page") {
                        slot.view.update(cx, |view, cx| view.close(window, cx));
                    }
                    // Exercise the no-runtime placeholder, not another native
                    // remote view recreated by prepare_browsers during render.
                    this.runtime = None;
                }
            }
            cx.notify();
        });
        cx.run_until_parked();
        let at = view.update(cx, |this, _| this.bounds.borrow()["page"].center());
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        view.update_in(cx, |this, window, cx| {
            assert_eq!(this.model.focused_pane().as_deref(), Some("page"), "{branch}");
            assert_eq!(this.focused_pane.as_deref(), Some("page"), "{branch}");
            let reply = this.run_as("pane.menu", json!({}), false, window, cx);
            assert!(reply.get("error").is_none(), "{reply}");
            let overlay = this.overlays.last().unwrap();
            assert_eq!(this.copies[&overlay.slot].inst.props["target"]["pane"], "page", "{branch}");
            let id = overlay.id.clone();
            this.close_overlay(&id, window, cx);
        });
    }
    view.update_in(cx, |this, window, cx| {
        // Supply the synthetic document's mutation permission, not a real
        // machine/connection. The browser has no terminal to kill, and this
        // disconnected slot cannot schedule remote document writes.
        this.documents.entry("remote".into()).or_default().available = true;
        let reply = this.run_as("pane.close", json!({}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert!(this.model.tab_of("page").is_none());
        assert!(this.model.tab_of("term").is_some(), "untargeted close must leave the neighboring terminal alive");
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_tab_commands_preserve_mixed_layout_and_last_close() {
    in_own_process("browser_tab_model_commands");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_tab_model_commands(cx: &mut TestAppContext) {
    if !running_alone("browser_tab_model_commands") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        // Never instantiate a local CEF page in a fake display. Exercise the
        // public commands against a locally owned model with runtime detached.
        for (_, slot) in this.browsers.drain() { slot.view.update(cx, |v, cx|v.close(window, cx)); }
        this.runtime = None;
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry("".into()).or_default().available = true;
        this.person.browser_url = "https://homepage.test/".into();
        let run = |this: &mut super::AppWindow, name: &str, args| {
            let result = this.run_as(name, args, false, window, cx);
            assert!(result.get("error").is_none(), "{name}: {result}");
            result
        };
        let mut run = run;
        let new = run(this, "browser.tab.new", json!({"pane":"page"}));
        let id = new["tab"].as_str().unwrap().to_owned();
        let saved = this.model.tab_of("page").unwrap().root.find("page").unwrap().content().unwrap();
        let super::Content::Browser { url, tabs } = saved else { panic!() };
        assert_eq!(url, "https://homepage.test/");
        assert_eq!(tabs.items.len(), 2);
        assert_eq!(tabs.items[0].url, "https://example.com");
        let initial = tabs.items[0].id.clone();
        let third = run(this, "browser.tab.new", json!({"pane":"page"}))["tab"].clone();
        run(this, "browser.tab.move", json!({"pane":"page","tab":id,"index":0}));
        run(this, "browser.tab.select", json!({"pane":"page","tab":initial}));
        assert_eq!(run(this, "browser.tab.next", json!({"pane":"page"}))["tab"], third);
        assert_eq!(run(this, "browser.tab.next", json!({"pane":"page"}))["tab"], id);
        assert_eq!(run(this, "browser.tab.prev", json!({"pane":"page"}))["tab"], third);
        run(this, "browser.tab.close", json!({"pane":"page","tab":third}));
        run(this, "browser.tab.close", json!({"pane":"page","tab":id}));
        assert!(this.model.tab_of("term").is_some());
        run(this, "browser.tab.close", json!({"pane":"page"}));
        assert!(this.model.tab_of("page").is_none());
        assert!(this.model.tab_of("term").is_some());

        let other = super::Node::block("other-page", super::Content::Browser { url: "about:blank".into(), tabs: Default::default() });
        this.model.add_space("other", "Other", "", super::Tab::with_pane("other-tab", "Browser", other));
        let pane = run(this, "browser.new", json!({"space":"s","url":"about:blank"}))["pane"].clone();
        let reopened = run(this, "browser.tab.reopen", json!({"pane":pane}));
        assert_ne!(reopened["tab"], initial);
        assert_ne!(reopened["tab"], id);
        let node = this.model.tab_of(pane.as_str().unwrap()).unwrap().root.find(pane.as_str().unwrap()).unwrap();
        let Some(super::Content::Browser { url, tabs }) = node.content() else { panic!() };
        assert_eq!(url, "https://example.com", "last tab of the closed pane reopens first");
        assert_eq!(tabs.items.len(), 2);
        let reply = this.run_as("browser.tab.reopen", json!({"pane":"other-page"}), false, window, cx);
        assert_eq!(reply["error"], "No recently closed browser tabs in this workspace");
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_live_move_checks_owners_and_removes_empty_pane() {
    in_own_process("browser_live_move_model");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_live_move_model(cx: &mut TestAppContext) {
    if !running_alone("browser_live_move_model") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        for (_, slot) in this.browsers.drain() { slot.view.update(cx, |v, cx| v.close(window, cx)); }
        this.runtime = None;
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry("".into()).or_default().available = true;
        for (workspace, tab, pane) in [("s", "target-tab", "target"), ("other", "other-tab", "other-page")] {
            let node = super::Node::block(pane, super::Content::Browser { url:"https://target.test/".into(), tabs:Default::default() });
            let tab = super::Tab::with_pane(tab, "Browser", node);
            if workspace == "s" { this.model.add_tab(workspace, tab); }
            else { this.model.add_space(workspace, "Other", "", tab); }
        }
        let source = this.model.tab("tab").unwrap().root.clone();
        for target in ["other-page", "missing", "term", "page"] {
            let reply = this.run_as("browser.tab.move_to_pane", json!({"pane":"page","target":target}), false, window, cx);
            assert!(reply["error"].is_string(), "{target}: {reply}");
            assert_eq!(this.model.tab("tab").unwrap().root, source);
        }
        let moved = this.run_as("browser.tab.move_to_pane", json!({"pane":"page","target":"target"}), false, window, cx);
        assert!(moved["error"].is_null(), "{moved}");
        assert_ne!(moved["tab"], "initial", "two legacy initial tabs cannot alias");
        let node = this.model.tab("target-tab").unwrap().root.find("target").unwrap();
        let Some(super::Content::Browser { tabs, url }) = node.content() else { panic!() };
        assert_eq!(tabs.items.len(), 2);
        assert_eq!(tabs.items[0].url, "https://target.test/");
        assert_eq!(url, "https://example.com");
        assert_eq!(moved["tab"], tabs.selected);
        assert_eq!(this.model.focused_pane().as_deref(), Some("target"));
        assert!(this.model.tab_of("page").is_none());
        assert!(this.model.tab_of("term").is_some());
        assert!(!this.closed_browser_urls.contains_key("s"), "moving is not closing a URL");

        // Split a terminal in a different layout tab, preserving live-tab identity.
        let split = this.transfer_browser_tab("target", moved["tab"].as_str(), "term", Some(crate::layout::Edge::Left), window, cx).unwrap();
        let pane = split["pane"].as_str().unwrap();
        assert_eq!(split["tab"], moved["tab"]);
        let root = &this.model.tab_of("term").unwrap().root;
        assert_eq!(root.panes().iter().map(|node| node.id.as_str()).collect::<Vec<_>>(), [pane, "term"]);
        assert_eq!(this.model.focused_pane().as_deref(), Some(pane));
        let Some(super::Content::Browser { tabs, .. }) = this.model.tab_of("target").unwrap().root.find("target").unwrap().content() else { panic!() };
        assert_eq!(tabs.selected, "initial", "the source selects its remaining tab");
        assert_eq!(tabs.items.len(), 1);
        let before = root.clone();
        assert!(this.transfer_browser_tab(pane, None, pane, Some(crate::layout::Edge::Bottom), window, cx).is_err());
        assert_eq!(this.model.tab_of("term").unwrap().root, before, "rejected split leaves the layout intact");
    });
}

#[test]
fn restored_browser_tabs_are_manageable_without_native_pages() {
    in_own_process("browser_tabs_restored_commands");
}

#[gpui::test]
fn browser_tabs_restored_commands(cx: &mut TestAppContext) {
    if !running_alone("browser_tabs_restored_commands") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            for (_, slot) in this.browsers.drain() { slot.view.update(cx, |v, cx|v.close(window, cx)); }
            this.runtime = None;
        }
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry("".into()).or_default().available = true;
        let tab = this.model.tab_of("page").unwrap().id.clone();
        let node = this.model.tab_mut(&tab).unwrap().root.find_mut("page").unwrap();
        let super::Kind::Block { content: super::Content::Browser { url, tabs } } = &mut node.kind else { panic!() };
        tabs.ensure(url);
        tabs.insert("restored".into(), "https://restored.test".into());
        *url = tabs.url().unwrap().into();
        this.sync(window, cx);
        for (name, args) in [
            ("browser.tab.select", json!({"pane":"page","tab":"initial"})),
            ("browser.tab.move", json!({"pane":"page","tab":"restored","index":0})),
            ("browser.tab.close", json!({"pane":"page","tab":"restored"})),
        ] {
            let reply = this.run_as(name, args, false, window, cx);
            assert!(reply.get("error").is_none(), "{name}: {reply}");
        }
        let unchanged = this.model.tab_of("page").unwrap().root.clone();
        for args in [json!({"pane":"page","tab":42}), json!({"pane":"page","tab":"missing"})] {
            let reply = this.run_as("browser.tab.select", args, false, window, cx);
            assert!(reply.get("error").is_some(), "{reply}");
            assert_eq!(this.model.tab_of("page").unwrap().root, unchanged);
        }
        let reply = this.run_as("browser.tab.close", json!({"pane":"page"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert!(this.model.tab_of("page").is_none());
        assert!(this.model.tab_of("term").is_some());
    });
}

#[test]
fn final_browser_workspace_closes_transactionally_without_terminal_confirmation_bypass() {
    in_own_process("browser_final_workspace_close");
}

#[gpui::test]
fn browser_final_workspace_close(cx: &mut TestAppContext) {
    if !running_alone("browser_final_workspace_close") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        #[cfg(all(feature = "browser", target_os = "linux"))]
        {
            for (_, slot) in this.browsers.drain() { slot.view.update(cx, |v, cx|v.close(window, cx)); }
            this.runtime = None;
        }
        this.model = super::Model::default();
        let mut tabs = crate::browser_tabs::BrowserTabs::default();
        tabs.ensure("https://sole.test");
        this.model.add_space("sole", "Browser only", "", super::Tab::with_pane("sole-tab", "Browser", super::Node::block("sole-pane", super::Content::Browser { url:"https://sole.test".into(), tabs })));
        this.documents.entry("".into()).or_default().available = true;
        // A fixed layout and an unavailable document must fail without ever
        // publishing an empty durable tab list or silently regenerating IDs.
        this.model.tab_mut("sole-tab").unwrap().root.find_mut("sole-pane").unwrap().closable = Some(false);
        let fixed = this.model.tab("sole-tab").unwrap().root.clone();
        let reply = this.run_as("browser.tab.close", json!({"pane":"sole-pane"}), false, window, cx);
        assert!(reply.get("error").is_some(), "{reply}");
        assert_eq!(this.model.tab("sole-tab").unwrap().root, fixed);
        this.model.tab_mut("sole-tab").unwrap().root.find_mut("sole-pane").unwrap().closable = Some(true);
        this.documents.get_mut("").unwrap().available = false;
        let protected = this.model.tab("sole-tab").unwrap().root.clone();
        let reply = this.run_as("browser.tab.close", json!({"pane":"sole-pane"}), false, window, cx);
        assert!(reply.get("error").is_some(), "{reply}");
        assert_eq!(this.model.tab("sole-tab").unwrap().root, protected);
        this.documents.get_mut("").unwrap().available = true;
        let reply = this.run_as("browser.tab.close", json!({"pane":"sole-pane"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert!(this.model.spaces.is_empty(), "sole browser workspace must really close");

        // Other spaces' terminals must not be confirmed/killed as a side effect.
        this.model.add_space("other", "Unrelated", "", super::Tab::with_pane("other-tab", "Terminal", super::Node::block("other-pane", super::Content::Terminal { terminal:"keep-me".into() })));
        this.model.add_space("web", "Browser", "", super::Tab::with_pane("web-tab", "Browser", super::Node::block("web-pane", super::Content::Browser { url:"https://sole.test".into(), tabs:Default::default() })));
        let closing = this.closing_terminals.clone();
        let reply = this.run_as("browser.tab.close", json!({"pane":"web-pane"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert!(this.model.space("web").is_none());
        assert!(this.model.tab_of("other-pane").is_some());
        assert_eq!(this.closing_terminals, closing);
        let reply = this.run_as("space.close", json!({"id":"other"}), false, window, cx);
        assert!(reply.get("error").is_some(), "terminal close confirmation must remain required: {reply}");
        assert!(this.model.tab_of("other-pane").is_some());
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn queued_tab_selection_and_page_commands_reconcile_before_render() {
    in_own_process("browser_selected_owner_before_render");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_selected_owner_before_render(cx: &mut TestAppContext) {
    if !running_alone("browser_selected_owner_before_render") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        for (_, slot) in this.browsers.drain() { slot.view.update(cx, |v, cx|v.close(window, cx)); }
        this.runtime = None;
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry("".into()).or_default().available = true;
        let mut tabs = crate::browser_tabs::BrowserTabs::default();
        tabs.ensure("https://a.test");
        tabs.insert("b".into(), "https://b.test".into());
        tabs.select("initial");
        let super::Kind::Block { content } = &mut this.model.tab_mut("tab").unwrap().root.find_mut("page").unwrap().kind else { panic!() };
        *content = super::Content::Browser { url:"https://a.test".into(), tabs:tabs.clone() };
        // Construct the native owner but never yield to its CEF creation timer:
        // all queued actions and assertions run in this single window update.
        let runtime = herdr_shell::ShellRuntime::new_isolated_with_components(crate::browser_chrome::components()).unwrap();
        this.runtime = Some(runtime);
        this.prepare_browsers(window, cx);
        let native = this.browsers["page"].view.clone();
        this.runtime = None;
        let reply = this.run_as("browser.tab.select", json!({"pane":"page","tab":"b"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert_eq!(native.read(cx).current_url(), "https://b.test");
        for command in ["browser.back", "browser.forward", "browser.reload", "browser.stop"] {
            let reply = this.run_as(command, json!({"pane":"page"}), false, window, cx);
            assert!(reply.get("error").is_none(), "{command}: {reply}");
            assert_eq!(native.read(cx).current_url(), "https://b.test");
        }
        let reply = this.run_as("browser.navigate", json!({"pane":"page","url":"https://c.test"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert_eq!(native.read(cx).current_url(), "https://c.test");
        let state = crate::browser_chrome::state("page");
        assert_eq!(state["active_tab"], "b");
        assert_eq!(state["tabs"][0]["url"], "https://a.test");
        assert_eq!(state["tabs"][1]["url"], "https://c.test");
        // A new selected tab immediately takes ownership too; no interim page
        // creation, and no accidental load/history mutation of A or B.
        let new = this.run_as("browser.tab.new", json!({"pane":"page","url":"https://new.test"}), false, window, cx);
        assert!(new.get("error").is_none(), "{new}");
        let reply = this.run_as("browser.navigate", json!({"pane":"page","url":"https://new-c.test"}), false, window, cx);
        assert!(reply.get("error").is_none(), "{reply}");
        assert_eq!(native.read(cx).current_url(), "https://new-c.test");
        let state = crate::browser_chrome::state("page");
        assert_eq!(state["active_tab"], new["tab"]);
        assert_eq!(state["tabs"][0]["url"], "https://a.test");
        assert_eq!(state["tabs"][1]["url"], "https://c.test");
        assert!(state["tabs"].as_array().unwrap().iter().all(|t|t["loaded"] == false));
        // Explicit teardown before any task can initialize CEF in fake GPUI.
        this.browsers.remove("page");
        native.update(cx, |native, cx|native.close(window, cx));
    });
}

#[cfg(not(all(feature = "browser", target_os = "linux")))]
#[test]
fn browser_menu_and_edit_commands_fail_closed_without_native_feature() {
    in_own_process("browser_context_default_off");
}

#[cfg(not(all(feature = "browser", target_os = "linux")))]
#[gpui::test]
fn browser_context_default_off(cx: &mut TestAppContext) {
    if !running_alone("browser_context_default_off") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        for name in ["browser.copy", "browser.cut", "browser.paste", "browser.address_context", "browser.context_action", "browser.devtools"] {
            let args = match name {
                "browser.address_context" => json!({"pane":"page", "owner":"7"}),
                "browser.context_action" => json!({"pane":"page", "token":"1", "action":"open_link_new_tab"}),
                _ => json!({"pane":"page"}),
            };
            let reply = this.run_as(name, args, false, window, cx);
            assert!(reply["error"].as_str().unwrap().contains("Browser unavailable"), "{name}: {reply}");
        }
        let state = crate::browser_chrome::state("page");
        assert_eq!(state["available"], false);
        assert!(state["context"].is_null());
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
fn browser_test_core(id: &str) -> std::sync::Arc<super::Core> {
    let mut core = crate::hc::offline();
    std::sync::Arc::get_mut(&mut core).unwrap().hello = json!({"core":{"id":id}});
    core
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_machine_guard() {
    in_own_process("browser_profile_transition");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_profile_transition(cx: &mut TestAppContext) {
    if !running_alone("browser_profile_transition") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        this.core = browser_test_core("local");
        this.documents.entry(String::new()).or_default().available = true;
        this.model.space_mut("s").unwrap().machine = None;
        this.prepare_browsers(window, cx);
        let old = this.browsers["page"].view.clone();
        this.model.add_tab("s", super::Tab::with_pane("second", "Browser", super::Node::block("second-page", super::Content::Browser { url: "https://second.test".into(), tabs: Default::default() })));
        this.model.select_tab("second");
        this.prepare_browsers(window, cx);
        assert_eq!(this.browsers["page"].view, old);
        assert!(this.browsers.contains_key("second-page"));
        this.model.space_mut("s").unwrap().machine = Some("other".into());
        this.prepare_browsers(window, cx);
        assert!(!this.browsers.contains_key("page"));
        assert_eq!(crate::browser_chrome::state("second-page")["remote"], true);
        old.update(cx, |page, cx| page.navigate("https://late.test".into(), window, cx));
        assert_eq!(old.read(cx).current_url(), "https://example.com");
        this.model.space_mut("s").unwrap().machine = None;
        this.prepare_browsers(window, cx);
        assert!(this.browsers.is_empty(), "must not silently reuse the local profile after a machine change");

        // The incoming remote doc qualifies s as box/s. Even differently named
        // panes of a local box/s must be retired before that document lands.
        let incoming = crate::mirror::Document::capture(&this.model, None);
        this.model.space_mut("s").unwrap().id = "box/s".into();
        this.model.active = Some("box/s".into());
        this.prepare_browsers(window, cx);
        assert!(this.browsers.contains_key("second-page"));
        this.documents.entry("box".into()).or_default().connected = true;
        let read = crate::mirror_sync::Outcome::Read(incoming, 1);
        this.documents_updated(None, vec![("box".into(), read)], window, cx);
        assert!(this.browsers.is_empty());
        this.prepare_browsers(window, cx);
        assert!(!this.browsers.contains_key("second-page"), "ambiguous ownership must stay blocked");
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_profile_reset_confirmation_guards() {
    in_own_process("browser_profile_reset_confirmation");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_profile_reset_confirmation(cx: &mut TestAppContext) {
    if !running_alone("browser_profile_reset_confirmation") { return; }
    let (view, cx) = review_browser_window(cx);
    let path = crate::browser::profile_path(&crate::mods::app_dir().join("browser-profiles"), "s");
    view.update_in(cx, |this, window, cx| {
        this.core = browser_test_core("local");
        this.documents.entry(String::new()).or_default().available = true;
        let ask = |this: &mut super::AppWindow, person, window: &mut gpui::Window, cx: &mut gpui::Context<super::AppWindow>| {
            this.run_as("browser.clear_data", json!({"space":"s"}), person, window, cx)
        };
        assert!(ask(this, true, window, cx)["error"].as_str().unwrap().contains("local workspace"));
        this.model.space_mut("s").unwrap().machine = None;
        this.prepare_browsers(window, cx);
        std::fs::write(path.join("Cookies"), "keep").unwrap();
        assert!(ask(this, false, window, cx)["error"].is_string());
        assert!(this.run_as("browser.clear_data", json!({"space":"s", "confirmed":true}), true, window, cx)["error"].is_string());
        assert_eq!(ask(this, true, window, cx)["asked"], "confirmation");
        let token = this.browser_clear_confirmation.as_ref().unwrap().overlay.clone();
        let slot = &this.overlays.iter().find(|overlay| overlay.id == token).unwrap().slot;
        let warning = this.copies[slot].inst.props["detail"].as_str().unwrap();
        for consequence in ["cookies", "site storage", "cache", "signed out"] {
            assert!(warning.contains(consequence), "missing warning about {consequence}");
        }
        let confirmation = json!({"confirmation":token});
        assert!(this.run_as("browser.clear_data", confirmation.clone(), false, window, cx)["error"].is_string());
        this.close_overlay(&token, window, cx);
        assert!(this.run_as("browser.clear_data", confirmation, true, window, cx)["error"].is_string());
        assert_eq!(std::fs::read_to_string(path.join("Cookies")).unwrap(), "keep");

        assert_eq!(ask(this, true, window, cx)["asked"], "confirmation");
        let token = this.browser_clear_confirmation.as_ref().unwrap().overlay.clone();
        this.documents.get_mut("").unwrap().version += 1;
        let rejected = this.run_as("browser.clear_data", json!({"confirmation":token}), true, window, cx);
        assert!(rejected["error"].as_str().unwrap().contains("layout changed"));
        assert_eq!(std::fs::read_to_string(path.join("Cookies")).unwrap(), "keep");
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_machine_guard_document_changes() {
    in_own_process("browser_profile_documents");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_profile_documents(cx: &mut TestAppContext) {
    use super::browser_profiles::Access;
    use crate::mirror_sync::Outcome;
    if !running_alone("browser_profile_documents") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        this.core = browser_test_core("first");
        this.model.space_mut("s").unwrap().machine = None;
        this.documents.entry(String::new()).or_default().available = true;
        this.prepare_browsers(window, cx);
        let original = this.browsers["page"].view.clone();
        let doc = crate::mirror::Document::capture(&this.model, None);
        this.documents.entry("box".into()).or_default().connected = true;
        this.documents_updated(None, vec![("box".into(), Outcome::Read(doc.clone(), 1))], window, cx);
        this.model.active = Some("box/s".into());
        this.prepare_browsers(window, cx);
        assert_eq!(crate::browser_chrome::state("box/page")["remote"], true);
        this.model.active = Some("s".into());
        this.prepare_browsers(window, cx);
        assert_eq!(this.browsers["page"].view, original, "qualified ids are independent");

        this.reconnected(browser_test_core("second"), window, cx);
        assert!(!this.browsers.contains_key("page"), "retire old local ownership before swapping cores");
        this.documents_updated(None, vec![(String::new(), Outcome::Unavailable("offline".into()))], window, cx);
        this.prepare_browsers(window, cx);
        assert!(!this.browsers.contains_key("page"));
        this.documents_updated(None, vec![(String::new(), Outcome::Read(doc.clone(), 1))], window, cx);
        this.prepare_browsers(window, cx);
        let owner = crate::browser::profile_path(&crate::mods::app_dir().join("browser-profiles"), "s").with_extension("owner");
        let first = this.browser_profiles["s"].clone();
        assert!(matches!(*first, Access::Review));
        this.choose_profile("s", "page", &first, false, cx);
        this.choose_profile("s", "page", &first, true, cx);
        this.prepare_browsers(window, cx);
        assert!(!this.browsers.contains_key("page"));
        assert_eq!(std::fs::read_to_string(&owner).unwrap(), "first");
        let cancelled = this.browser_profiles["s"].clone();
        assert!(matches!(*cancelled, Access::Cancelled));
        this.choose_profile("s", "page", &cancelled, false, cx);
        let stale = this.browser_profiles["s"].clone();
        this.documents_updated(None, vec![(String::new(), Outcome::Read(doc, 2))], window, cx);
        this.prepare_browsers(window, cx);
        this.choose_profile("s", "page", &stale, true, cx);
        assert!(matches!(*this.browser_profiles["s"], Access::Review));
        let current = this.browser_profiles["s"].clone();
        this.choose_profile("s", "page", &current, true, cx);
        this.prepare_browsers(window, cx);
        assert_ne!(this.browsers["page"].view, original);
        assert_eq!(std::fs::read_to_string(&owner).unwrap(), "second");
        this.documents_updated(None, vec![(String::new(), Outcome::Read(Default::default(), 3))], window, cx);
        assert!(!this.browsers.contains_key("page"));
        assert!(!this.browsers.contains_key("box/page"), "the old core must not retain a remote stream");
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_machine_guard_late_events_and_profile_errors() {
    in_own_process("browser_profile_errors");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_profile_errors(cx: &mut TestAppContext) {
    use super::browser_profiles::Access;
    if !running_alone("browser_profile_errors") { return; }
    let (view, cx) = review_browser_window(cx);
    let path = crate::browser::profile_path(&crate::mods::app_dir().join("browser-profiles"), "s");
    std::fs::create_dir_all(&path).unwrap(); // Legacy site data, no owner marker.
    view.update_in(cx, |this, _, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.core = browser_test_core("local");
        let remote = this.browsers["page"].view.clone();
        remote.update(cx, |_, cx| cx.emit(crate::browser::BrowserEvent::Navigated {
            tab: "initial".into(), url: "https://stale.test".into(),
        }));
        // The event is queued, but the model has moved before the next render.
        this.model.space_mut("s").unwrap().machine = None;
        cx.notify();
    });
    cx.run_until_parked();
    view.update_in(cx, |this, window, cx| {
        let Some(super::Content::Browser { url, .. }) = this.model.tab("tab").unwrap().root.find("page").unwrap().content() else { panic!() };
        assert_eq!(url, "https://example.com");
        let prompt = this.browser_profiles["s"].clone();
        assert!(matches!(*prompt, Access::Review));
        std::fs::create_dir(path.with_extension("owner")).unwrap();
        this.choose_profile("s", "page", &prompt, true, cx);
        this.prepare_browsers(window, cx);
        let error = this.browser_profiles["s"].clone();
        assert!(matches!(*error, Access::Error(_)));
        assert!(!this.browsers.contains_key("page"));
        let marker = path.with_extension("owner");
        std::fs::remove_dir(&marker).unwrap();
        this.choose_profile("s", "page", &error, false, cx);
        this.prepare_browsers(window, cx);
        assert!(matches!(*this.browser_profiles["s"], Access::Review));
        assert!(!this.browsers.contains_key("page"));

        // Failed marker removal must revoke even a matching owner after restart.
        std::fs::create_dir(&marker).unwrap();
        super::browser_profiles::note_remote_profile(&mut this.browser_profiles, "s");
        std::fs::remove_dir(&marker).unwrap();
        std::fs::write(&marker, "local").unwrap();
        this.browser_profiles.clear();
        this.prepare_browsers(window, cx);
        let review = this.browser_profiles["s"].clone();
        assert!(matches!(*review, Access::Review));
        assert!(!this.browsers.contains_key("page"));
        this.choose_profile("s", "page", &review, true, cx);
        this.prepare_browsers(window, cx);
        assert!(this.browsers.contains_key("page"));
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_machine_guard_qualified_collisions() {
    in_own_process("browser_qualified_collisions");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_qualified_collisions(cx: &mut TestAppContext) {
    if !running_alone("browser_qualified_collisions") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        this.core = browser_test_core("local");
        this.documents.entry(String::new()).or_default().available = true;
        let mut remote = super::Model::default();
        remote.add_space("other", "Remote", "", super::Tab::with_pane("tab", "Browser", super::Node::block("page", super::Content::Browser { url: "https://remote.test".into(), tabs: Default::default() })));
        let incoming = crate::mirror::Document::capture(&remote, None);
        for (tab, pane) in [("local-tab", "box/page"), ("box/tab", "local-page")] {
            this.model.spaces.clear();
            this.model.add_space("local", "Local", "", super::Tab::with_pane(tab, "Browser", super::Node::block(pane, super::Content::Browser { url: "https://local.test".into(), tabs: Default::default() })));
            this.prepare_browsers(window, cx);
            let old = this.browsers[pane].view.clone();
            this.discard_replaced_browsers(&incoming, Some("box"), window, cx);
            assert!(!this.browsers.contains_key(pane), "retire {pane} before installation");
            old.update(cx, |page, cx| page.navigate("https://late.test".into(), window, cx));
            assert_eq!(old.read(cx).current_url(), "https://local.test");
            incoming.replace(&mut this.model, Some("box"));
            for space in ["box/other", "local"] {
                this.model.active = Some(space.into());
                this.prepare_browsers(window, cx);
                assert!(this.browsers.is_empty(), "ambiguous {pane} in {space}");
            }
            for name in ["browser.navigate", "browser.tab.new", "browser.new"] {
                let args = json!({"pane":pane,"url":"https://wrong.test","place":"right"});
                assert!(this.browser_command(name, &args, window, cx).is_err(), "{name}");
            }
        }
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn browser_machine_guard_navigation() {
    in_own_process("browser_navigation_replacement");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn browser_navigation_replacement(cx: &mut TestAppContext) {
    if !running_alone("browser_navigation_replacement") { return; }
    let (view, cx) = review_browser_window(cx);
    view.update_in(cx, |this, window, cx| {
        this.core = browser_test_core("local");
        this.documents.entry(String::new()).or_default().available = true;
        this.model.space_mut("s").unwrap().machine = None;
        this.prepare_browsers(window, cx);
        let old = this.browsers["page"].view.clone();
        let same = crate::mirror::Document::capture(&this.model, None);
        this.discard_replaced_browsers(&same, None, window, cx);
        assert_eq!(this.browsers["page"].view, old);
        old.update(cx, |_, cx| cx.emit(crate::browser::BrowserEvent::Navigated {
            tab: "initial".into(), url: "https://example.com".into(),
        }));
        let mut next = super::Model::default();
        same.replace(&mut next, None);
        let node = next.tab_mut("tab").unwrap().root.find_mut("page").unwrap();
        let super::Kind::Block { content: super::Content::Browser { url, .. } } = &mut node.kind else { panic!() };
        *url = "https://replacement.test".into();
        let replacement = crate::mirror::Document::capture(&next, None);
        this.discard_replaced_browsers(&replacement, None, window, cx);
        assert!(!this.browsers.contains_key("page"));
        replacement.replace(&mut this.model, None);
        this.prepare_browsers(window, cx);
        assert_ne!(this.browsers["page"].view, old);
    });
    cx.run_until_parked();
    view.update_in(cx, |this, window, cx| {
        let Some(super::Content::Browser { url, .. }) = this.model.tab("tab").unwrap().root.find("page").unwrap().content() else { panic!() };
        assert_eq!(url, "https://replacement.test");
        this.browsers["page"].view.update(cx, |_, cx| cx.emit(crate::browser::BrowserEvent::Navigated {
            tab: "initial".into(), url: url.clone(),
        }));
        this.browser_command("browser.navigate", &json!({"pane":"page","url":"https://newer.test"}), window, cx).unwrap();
    });
    cx.run_until_parked();
    view.update(cx, |this, _| {
        let Some(super::Content::Browser { url, tabs }) = this.model.tab("tab").unwrap().root.find("page").unwrap().content() else { panic!() };
        assert_eq!(url, "https://newer.test");
        assert_eq!(tabs.url(), Some(url.as_str()));
    });
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[test]
fn web_links_split_and_reuse_only_the_origin_space() {
    in_own_process("web_link_routes");
}

#[cfg(all(feature = "browser", target_os = "linux"))]
#[gpui::test]
fn web_link_routes(cx: &mut TestAppContext) {
    if !running_alone("web_link_routes") { return; }
    let (view, cx) = open_window(cx, "fixture", "", json!({"id":"root","type":"row","children":[]}));
    cx.update(|_, cx| herdr_shell::open_url("https://onboarding.invalid", cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://onboarding.invalid"));
    std::fs::write(crate::mods::app_dir().join("mods/fixture/link.js"),
        "export function handleLink({ link }) { return link; }").unwrap();
    let browser_node = |id| super::Node::block(id, super::Content::Browser {
        url: "https://other.invalid".into(), tabs: Default::default(),
    });
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.model.add_space("s", "Source", "", super::Tab::new("tab", "", "term", "t1"));
        this.model.add_space("other", "Other", "", super::Tab::with_pane("elsewhere", "", browser_node("unrelated")));
        let mut click = crate::links::resolve("https://first.invalid", None, false).click(&Default::default()).unwrap();
        click.handlers.push(("fixture".into(), json!("handled")));
        this.handle_link("term", "t1", &click, window, cx);
    });
    cx.run_until_parked();
    view.update_in(cx, |this, window, cx| {
        assert!(this.link_errors.is_empty(), "{:?}", this.link_errors);
        assert_eq!(this.model.tab("tab").unwrap().root.panes().len(), 1);
        let mut click = crate::links::resolve("https://first.invalid", None, false).click(&Default::default()).unwrap();
        click.handlers.push(("fixture".into(), json!("pass")));
        this.handle_link("term", "t1", &click, window, cx);
    });
    cx.run_until_parked();
    let browser = view.update_in(cx, |this, window, cx| {
        let panes = this.model.tab("tab").unwrap().root.panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].id, "term");
        let browser = panes[1].id.clone();
        assert_eq!(this.model.focused_pane(), Some(browser.clone()));
        this.model.add_tab("s", super::Tab::new("second", "", "term2", "t2"));
        this.sync(window, cx);
        herdr_shell::open_url("https://second.invalid", cx);
        this.model.focus_pane("unrelated");
        browser
    });
    cx.run_until_parked();
    view.update(cx, |this, _| {
        assert_eq!(this.model.focused_pane(), Some(browser.clone()));
        let page = this.model.tab("tab").unwrap().root.find(&browser).unwrap();
        let Some(super::Content::Browser { url, tabs }) = page.content() else { panic!("missing browser") };
        assert_eq!(url, "https://second.invalid");
        assert_eq!(tabs.items.len(), 2);
        assert_eq!(tabs.items[0].url, "https://first.invalid");
    });

    view.update_in(cx, |this, window, cx| {
        assert!(this.model.split_with(&browser, super::Axis::Row, browser_node("another")));
        this.model.focus_pane(&browser);
        this.sync(window, cx);
        herdr_shell::open_url("https://focused.invalid", cx);
    });
    cx.run_until_parked();
    view.update_in(cx, |this, window, cx| {
        assert_eq!(this.model.focused_pane(), Some(browser.clone()));
        this.model.toggle_zoom("another");
        let click = crate::links::resolve("http://localhost:8000", None, false).click(&Default::default()).unwrap();
        this.handle_link("term", "t1", &click, window, cx);
    });
    cx.run_until_parked();
    let before = view.update_in(cx, |this, window, cx| {
        assert_eq!(this.model.focused_pane().as_deref(), Some("another"));
        let click = crate::links::resolve("https://remote.invalid", None, true).click(&Default::default()).unwrap();
        this.handle_link("term", "remote/t1", &click, window, cx);
        this.model.add_space("remote", "Remote", "", super::Tab::new("remote-tab", "", "remote-term", "remote/t2"));
        this.model.space_mut("remote").unwrap().machine = Some("remote".into());
        this.sync(window, cx);
        herdr_shell::open_url("https://remote.invalid", cx);
        this.model.focus_pane("term");
        this.model.tab("tab").unwrap().root.clone()
    });
    cx.run_until_parked();
    view.update(cx, |this, _| {
        assert_eq!(this.model.tab("tab").unwrap().root, before);
        assert_eq!(this.model.tab("remote-tab").unwrap().root.panes().len(), 1);
    });
    view.update_in(cx, |this, window, cx| {
        let slot = this.documents.entry("remote".into()).or_default();
        slot.available = true;
        slot.browser_destination = Some(crate::mirror_sync::BrowserDestination { id: "ssh-id".into(), ssh: true });
        let click = crate::links::resolve("http://localhost:8000", None, true).click(&Default::default()).unwrap();
        this.handle_link("remote-term", "remote/t2", &click, window, cx);
    });
    cx.run_until_parked();
    view.update_in(cx, |this, window, cx| {
        let panes = this.model.tab("remote-tab").unwrap().root.panes();
        assert_eq!(panes.len(), 2);
        assert!(panes[1].id.starts_with("remote/"));
        assert!(matches!(panes[1].content(), Some(super::Content::Browser { url, .. }) if url == "http://localhost:8000"));
        assert_eq!(this.model.tab("tab").unwrap().root, before);
        this.model.focus_pane("term");
        this.sync(window, cx);
        herdr_shell::open_url("https://stale.invalid", cx);
        this.model = super::Model::default();
    });
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://onboarding.invalid"));
}
