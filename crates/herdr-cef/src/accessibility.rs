use crate::{devtools, page};
use browser_surface::{
    ToRenderer,
    channel::Channel,
    message::{MAX_TEXT, MAX_TREE, NodeAction, pieces},
};
use cef::*;
use serde_json::json;
use std::{cell::RefCell, collections::HashMap, sync::Arc};

const EVERY: i64 = 350;
const DEPTH: u32 = 32;
const WORLD: &str = "herdr-assistive-technology";
const PRESS: &str = "function () {
    if (this instanceof HTMLElement && this.ownerDocument === document && this.isConnected
        && !this.closest(':disabled,[aria-disabled=true],[inert],input[type=file]')
        && this.checkVisibility({ visibilityProperty: true })) HTMLElement.prototype.click.call(this);
}";

struct Watch {
    channel: Arc<Channel>,
    said: String,
}

thread_local! {
    static WATCHES: RefCell<HashMap<i32, Watch>> = RefCell::default();
}

wrap_task! {
    struct Later { browser: i32, channel: Arc<Channel> }
    impl Task {
        fn execute(&self) {
            look(self.browser, self.channel.clone());
        }
    }
}

fn watched(browser: i32, channel: &Arc<Channel>) -> bool {
    WATCHES.with_borrow(|watches| watches.get(&browser).is_some_and(|watch| Arc::ptr_eq(&watch.channel, channel)))
}

pub fn watch(browser: i32, channel: Option<Arc<Channel>>) {
    let before = WATCHES.with_borrow_mut(|watches| watches.remove(&browser));
    let Some(channel) = channel else {
        if let Some(host) = before.and_then(|_| page::host_of(browser)) {
            devtools::ask(&host, "Accessibility.disable", json!({}), |_| {});
        }
        return;
    };
    let Some(host) = page::host_of(browser) else { return };
    WATCHES.with_borrow_mut(|watches| watches.insert(browser, Watch { channel: channel.clone(), said: String::new() }));
    devtools::ask(&host, "Accessibility.enable", json!({}), move |_| look(browser, channel));
}

fn look(browser: i32, channel: Arc<Channel>) {
    if !watched(browser, &channel) {
        return;
    }
    let Some(host) = page::host_of(browser) else { return watch(browser, None) };
    devtools::ask(&host, "Accessibility.getFullAXTree", json!({ "depth": DEPTH }), move |tree| {
        if !watched(browser, &channel) {
            return;
        }
        let text = tree.map(|tree| tree.to_string()).ok().filter(|text| text.len() <= MAX_TREE).unwrap_or_else(|| "{}".to_owned());
        let changed = WATCHES.with_borrow_mut(|watches| {
            watches.get_mut(&browser).filter(|watch| watch.said != text).map(|watch| watch.said.clone_from(&text)).is_some()
        });
        if changed {
            let channel = channel.clone();
            std::thread::spawn(move || {
                let cut: Vec<&str> = pieces(&text, MAX_TEXT).collect();
                for (part, piece) in cut.iter().enumerate() {
                    let message = ToRenderer::Tree { part: part as u32, parts: cut.len() as u32, text: (*piece).to_owned() };
                    if channel.send(&message, None).is_err() {
                        return;
                    }
                }
            });
        }
        post_delayed_task(ThreadId::UI, Some(&mut Later::new(browser, channel)), EVERY);
    });
}

pub fn act(browser: i32, frame: String, node: i32, action: NodeAction) {
    let Some(host) = page::host_of(browser) else { return };
    let resolver = host.clone();
    devtools::ask(&host, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": WORLD }), move |world| {
        let Some(context) = world.ok().and_then(|world| world["executionContextId"].as_i64()) else { return };
        let performer = resolver.clone();
        let question = json!({ "backendNodeId": node, "executionContextId": context, "objectGroup": WORLD });
        devtools::ask(&resolver, "DOM.resolveNode", question, move |found| {
            let Some(object) = found.ok().and_then(|found| found["object"]["objectId"].as_str().map(str::to_owned)) else { return };
            let (method, params) = match action {
                NodeAction::Focus => ("DOM.focus", json!({ "objectId": object })),
                NodeAction::Press => ("Runtime.callFunctionOn", json!({ "objectId": object, "returnByValue": true, "functionDeclaration": PRESS })),
            };
            let cleaner = performer.clone();
            devtools::ask(&performer, method, params, move |_| {
                devtools::ask(&cleaner, "Runtime.releaseObjectGroup", json!({ "objectGroup": WORLD }), |_| {});
            });
        });
    });
}
