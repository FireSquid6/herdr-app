use crate::{engine::on_browser_thread, page, surfaces};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Create { id: u64, url: Option<String> },
    Bind { id: u64, target: String, pane: String, host: String, generation: u64 },
    Revoke { id: u64, handle: String },
    Attached { id: u64, handle: String },
    Close { id: u64, target: String },
    Stats { id: u64 },
    Stop,
}

pub fn say(message: &Value) {
    let mut output = std::io::stdout().lock();
    let _ = writeln!(output, "{message}").and_then(|()| output.flush());
}

pub fn answer(id: u64, result: Result<Value, String>) {
    say(&match result {
        Ok(value) => json!({ "id": id, "result": value }),
        Err(error) => json!({ "id": id, "error": error }),
    });
}

pub fn listen() {
    std::thread::spawn(|| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Request>(&line) {
                Ok(Request::Stop) => break,
                Ok(request) => on_browser_thread(move || handle(request)),
                Err(error) => eprintln!("herdr-cef: ignored a malformed request: {error}"),
            }
        }
        on_browser_thread(page::stop);
    });
}

fn handle(request: Request) {
    match request {
        Request::Create { id, url } => page::create(url.as_deref().unwrap_or("about:blank"), move |target| answer(id, target.map(|target| json!({ "target": target })))),
        Request::Bind { id, target, pane, host, generation } => {
            answer(id, surfaces::bind(&target, pane, host, generation).map(|handle| json!({ "handle": handle.as_str() })));
        }
        Request::Revoke { id, handle } => {
            surfaces::revoke(&handle);
            answer(id, Ok(Value::Null));
        }
        Request::Attached { id, handle } => answer(id, Ok(json!({ "attached": surfaces::attached(&handle) }))),
        Request::Close { id, target } => answer(id, page::close(&target).map(|()| Value::Null)),
        Request::Stats { id } => answer(id, Ok(page::stats())),
        Request::Stop => page::stop(),
    }
}
