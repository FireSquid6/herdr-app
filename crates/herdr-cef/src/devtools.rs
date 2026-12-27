use cef::{Browser, BrowserHost, DevToolsMessageObserver, ImplBrowserHost, ImplDevToolsMessageObserver, Registration, WrapDevToolsMessageObserver, rc::Rc as _};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::atomic::{AtomicI32, Ordering},
};

type Reply = Box<dyn FnOnce(Result<Value, String>)>;

static NEXT: AtomicI32 = AtomicI32::new(1);

thread_local! {
    static WAITING: RefCell<HashMap<i32, Reply>> = RefCell::default();
}

cef::wrap_dev_tools_message_observer! {
    struct Observer {}
    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, id: i32, success: i32, result: Option<&[u8]>) {
            let Some(reply) = WAITING.with_borrow_mut(|waiting| waiting.remove(&id)) else { return };
            let value = serde_json::from_slice::<Value>(result.unwrap_or_default()).unwrap_or(Value::Null);
            reply(if success != 0 { Ok(value) } else { Err(value["message"].as_str().unwrap_or("the browser refused").to_owned()) });
        }
    }
}

pub fn observe(host: &BrowserHost) -> Option<Registration> {
    host.add_dev_tools_message_observer(Some(&mut Observer::new()))
}

pub fn ask(host: &BrowserHost, method: &str, params: Value, reply: impl FnOnce(Result<Value, String>) + 'static) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let message = json!({ "id": id, "method": method, "params": params }).to_string();
    WAITING.with_borrow_mut(|waiting| waiting.insert(id, Box::new(reply)));
    if host.send_dev_tools_message(Some(message.as_bytes())) != 1
        && let Some(reply) = WAITING.with_borrow_mut(|waiting| waiting.remove(&id))
    {
        reply(Err("the tab is not available".into()));
    }
}
