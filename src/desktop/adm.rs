//! Narrow ADM client: no user path can become a session identifier or stream address.
use super::{MAX_JSON, MAX_PNG, Socket, dimensions, is_secret};
use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone)]
pub(super) struct Adm {
    root: PathBuf,
    id: String,
    remote: bool,
}

impl Adm {
    pub fn owned_root(namespace: &str) -> PathBuf {
        let digest = crate::update::sha256(namespace.as_bytes());
        // Sway and WayVNC have short Unix socket path budgets.
        if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        }
        .join(format!("hda-{}", &digest[..20]))
    }

    pub fn new(namespace: &str, key: &str, remote: bool) -> Result<Self> {
        ensure!(is_secret(key), "Invalid ownership key");
        let mut number = u128::from_str_radix(key, 16)?;
        let mut name = [b'0'; 26];
        for digit in name.iter_mut().rev() {
            *digit = b"0123456789abcdefghijklmnopqrstuv"[(number % 32) as usize];
            number /= 32;
        }
        Ok(Self {
            root: Self::owned_root(namespace),
            id: format!("n-d{}", std::str::from_utf8(&name)?),
            remote,
        })
    }

    pub(super) fn selected(directory: &Path, id: &str) -> Self {
        Self {
            root: directory.parent().expect("validated ADM directory").to_owned(),
            id: id.to_owned(),
            remote: false,
        }
    }

    fn run(&self, args: &[&str]) -> Result<Value> {
        Self::command(args, Some(&self.root), Some(&self.directory()))
    }

    pub(super) fn command(args: &[&str], root: Option<&Path>, directory: Option<&Path>) -> Result<Value> {
        let program = std::env::var_os("HERDR_ADM").unwrap_or_else(|| OsString::from("adm"));
        let mut command = Command::new(program);
        if let Some(root) = root {
            command.env("ADM_RUNTIME_DIR", root);
        }
        let output = command
            .args(args)
            .stdin(Stdio::null())
            .env_remove("HERDR_DESKTOP_TOKEN")
            .env_remove("HERDR_DESKTOP")
            .env_remove("HERDR_DESKTOP_NAMESPACE")
            .env_remove("HERDR_DESKTOP_SESSION")
            .env_remove("HERDR_DESKTOP_WORKER")
            .env_remove("HERDR_BROWSER_WORKER")
            .output()
            .context("ADM unavailable; install the pinned runtime or set HERDR_ADM")?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = match directory {
                Some(path) => message.replace(&*path.to_string_lossy(), "[private desktop]"),
                None => message.into_owned(),
            };
            bail!(
                "ADM {}: {}",
                args[0],
                message.chars().take(500).collect::<String>().trim()
            );
        }
        ensure!(output.stdout.len() <= MAX_JSON as usize, "Oversized ADM response");
        serde_json::from_slice(&output.stdout).context("Invalid ADM response; install the pinned runtime")
    }

    fn directory(&self) -> PathBuf {
        self.root.join(&self.id)
    }

    fn verify(&self, value: &Value) -> Result<()> {
        ensure!(
            value["id"] == self.id
                && value["directory"]
                    .as_str()
                    .is_some_and(|dir| Path::new(dir) == self.directory()),
            "ADM ownership mismatch"
        );
        Ok(())
    }

    fn info_raw(&self) -> Result<Value> {
        let value = self.run(&["info", &self.id])?;
        self.verify(&value)?;
        Ok(value)
    }

    pub fn info(&self) -> Result<Value> {
        let info = self.info_raw()?;
        Ok(
            json!({"status":info["status"], "backend":info["backend"], "width":info["width"], "height":info["height"], "capabilities":info["capabilities"]}),
        )
    }

    pub fn create(&self, width: u16, height: u16) -> Result<Value> {
        dimensions(width, height, self.remote)?;
        let caps = self.run(&["capabilities"])?;
        ensure!(
            caps["available"] == true && caps["features"]["stream"] == true,
            "Isolated ADM stream unavailable: {}",
            caps["reason"].as_str().unwrap_or("backend does not support streaming")
        );
        let created = self.run(&[
            "create",
            "--name",
            &self.id[2..],
            "--width",
            &width.to_string(),
            "--height",
            &height.to_string(),
        ])?;
        self.verify(&created)?;
        let result = self
            .stream()
            .and_then(super::rfb::Reader::connect)
            .and_then(|_| self.info());
        if let Err(error) = result {
            self.destroy()
                .with_context(|| format!("Stream startup failed ({error:#}); the workspace needs cleanup"))?;
            return Err(error);
        }
        result
    }

    pub fn destroy(&self) -> Result<()> {
        match fs::symlink_metadata(self.directory()) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(metadata) => ensure!(metadata.is_dir(), "Invalid desktop session directory"),
        }
        self.info_raw()?;
        ensure!(
            self.run(&["destroy", &self.id])?["ok"] == true,
            "ADM did not confirm teardown"
        );
        Ok(())
    }

    fn socket(&self, discovery: &str, protocol: &str) -> Result<Socket> {
        let value = self.run(&[discovery, &self.id])?;
        ensure!(
            value["transport"] == "unix" && value["protocol"] == protocol,
            "Unsupported ADM {discovery} transport"
        );
        if discovery == "stream" {
            ensure!(value["readOnly"] == true, "ADM stream must be read-only");
        } else {
            ensure!(value["framing"] == "ndjson", "Unsupported ADM control framing");
        }
        let path = Path::new(value["socket"].as_str().context("ADM did not return a socket")?);
        let rel = path
            .strip_prefix(self.directory())
            .context("ADM socket is outside the selected desktop")?;
        ensure!(
            rel.components()
                .all(|component| matches!(component, Component::Normal(_))),
            "Invalid ADM socket path"
        );
        ensure!(
            fs::canonicalize(path)?.starts_with(fs::canonicalize(self.directory())?),
            "ADM socket escaped its desktop directory"
        );
        let socket = Socket::connect(path).with_context(|| format!("Cannot connect to ADM {discovery}"))?;
        socket.set_read_timeout(Some(Duration::from_secs(8)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        Ok(socket)
    }

    pub fn stream(&self) -> Result<Socket> {
        self.socket("stream", "rfb")
    }

    pub fn control(&self) -> Result<Control> {
        Ok(Control::from_socket(self.socket("control", "jsonrpc-2.0")?))
    }

    pub fn events(&self) -> Result<Events> {
        let mut control = self.control()?;
        control.call("window.subscribe", json!({}))?;
        let socket = control.socket.get_ref().try_clone()?;
        socket.set_read_timeout(None)?;
        let (send, read) = async_channel::bounded(64);
        std::thread::Builder::new()
            .name("desktop-events".into())
            .spawn(move || {
                while let Ok(event) = message(&mut control.socket) {
                    if event["method"] == "window.event" && send.force_send(event["params"].clone()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Events { socket, read })
    }

    fn screenshot(&self, params: &Value, control: &mut Option<Control>) -> Result<Value> {
        let directory = self.directory();
        let file = directory.join(format!("herdr-{}.png", super::secret()?));
        let path = file.to_str().context("Unsupported screenshot path")?;
        let capture = if let Some(id) = params["window"].as_u64() {
            self.call(control, "window.capture", json!({"id":id,"path":path}))
        } else {
            self.run(&["screenshot", &self.id, path])
        };
        let result = capture.and_then(|_| {
            let mut bytes = Vec::new();
            fs::File::open(&file)?
                .take(MAX_PNG as u64 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() <= MAX_PNG,
                "Invalid or oversized ADM screenshot"
            );
            Ok(json!({"data":STANDARD.encode(bytes)}))
        });
        match fs::remove_file(&file) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(%err, "Desktop screenshot cleanup failed")
            }
            _ => {}
        }
        result
    }

    fn call(&self, control: &mut Option<Control>, method: &str, params: Value) -> Result<Value> {
        if control.is_none() {
            *control = Some(self.control()?);
        }
        let result = control.as_mut().unwrap().call(method, params);
        if result.is_err() {
            control.take();
        } // Any ambiguous delivery drops the connection's held input.
        result
    }

    pub fn perform(&self, action: &str, params: &Value, control: &mut Option<Control>) -> Result<Value> {
        let params = if params.is_null() { json!({}) } else { params.clone() };
        ensure!(params.is_object(), "Desktop params must be an object");
        validate_input(action, &params)?;
        if let Some(feature) = feature(action) {
            // Every operation is explicitly allowlisted below. No arbitrary ADM RPC/CLI forwarding.
            if control.is_none() || !(interactive(action) || action == "pointer.button") {
                let info = self.info_raw()?;
                ensure!(
                    info["status"] == "running",
                    "Desktop is not running; restart or close it"
                );
                ensure!(
                    info["capabilities"][feature] == true,
                    "Desktop backend does not support {feature}"
                );
            }
        }
        match action {
            "info" => self.info(),
            "release" => {
                if let Some(mut control) = control.take() { control.call("input.release", json!({}))?; }
                Ok(json!({"ok":true}))
            }
            "exec" => {
                let argv = params["argv"].as_array().filter(|args| !args.is_empty()).context("Missing argv")?;
                let mut args = vec!["exec"];
                if !params["cwd"].is_null() {
                    let cwd = params["cwd"].as_str().context("Desktop cwd must be a path string")?;
                    ensure!(Path::new(cwd).is_absolute(), "Desktop cwd must be absolute on the owning machine");
                    args.extend(["--cwd", cwd]);
                }
                args.push(&self.id);
                for arg in argv { args.push(arg.as_str().context("argv entries must be strings")?); }
                self.run(&args)
            }
            "screenshot" => self.screenshot(&params, control),
            "resize" => {
                let (width, height) = size(&params)?;
                dimensions(width, height, self.remote)?;
                self.run(&["resize", &self.id, &width.to_string(), &height.to_string()])?;
                self.info()
            }
            "pointer.button" => {
                self.call(control, "input.move", coordinates(&params)?)?;
                self.call(control, "input.button", json!({"button":params["button"],"state":params["state"]}))
            }
            "input.drag" => self.call(control, "input.drag", params),
            "window.wait" => {
                let mut params = params;
                params["timeout"] = json!(params["timeout"].as_u64().unwrap_or(5000).min(7000));
                // Use a separate connection so a wait cannot consume held input.
                self.control()?.call("window.wait", params)
            }
            "window.focus" | "window.maximize" | "window.minimize" | "window.fullscreen" | "window.close" | "window.move" | "window.resize" => {
                self.call(control, "window.action", json!({"action":&action[7..],"id":params["id"],"values":params.get("values").cloned().unwrap_or(json!([]))}))
            }
            "ax.snapshot" | "ax.inspect" | "ax.click" | "ax.fill" => self.call(control, &format!("accessibility.{}", &action[3..]), params),
            op if interactive(op) || matches!(op, "window.list" | "clipboard.read" | "clipboard.write" | "clipboard.clear") => self.call(control, op, params),
            _ => bail!("Unknown desktop operation"),
        }
    }
}

fn validate_input(action: &str, params: &Value) -> Result<()> {
    // ADM standalone CLI can latch input past disconnect. Herdr grants must never do that.
    ensure!(
        !interactive(action) || params.get("latch").is_none(),
        "Desktop input belongs to its grant; latch is not supported"
    );
    Ok(())
}

#[test]
fn held_input_cannot_outlive_the_grant() {
    assert!(validate_input("input.keyState", &json!({"key":"a","state":"down","latch":true})).is_err());
    assert!(validate_input("input.keyState", &json!({"key":"a","state":"down"})).is_ok());
}

pub(super) fn interactive(action: &str) -> bool {
    matches!(
        action,
        "input.move"
            | "input.click"
            | "input.button"
            | "input.drag"
            | "input.key"
            | "input.keyState"
            | "input.type"
            | "input.scroll"
            | "input.release"
    )
}

pub(super) fn feature(action: &str) -> Option<&'static str> {
    match action.split_once('.').map_or(action, |(group, _)| group) {
        "window" => Some("windows"),
        "ax" => Some("accessibility"),
        "input" | "pointer" => Some("input"),
        "clipboard" => Some("clipboard"),
        "exec" => Some("exec"),
        "screenshot" => Some("screenshot"),
        "resize" => Some("resize"),
        _ => None,
    }
}

pub(super) fn size(params: &Value) -> Result<(u16, u16)> {
    let read = |field| {
        params[field]
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .context("Expected integer resolution")
    };
    Ok((read("width")?, read("height")?))
}

fn coordinates(params: &Value) -> Result<Value> {
    Ok(json!({"x":params["x"].as_u64().context("Missing x")?,"y":params["y"].as_u64().context("Missing y")?}))
}

pub(super) struct Events {
    socket: Socket,
    pub read: async_channel::Receiver<Value>,
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

pub(super) struct Control {
    socket: BufReader<Socket>,
    seq: u64,
}

impl Control {
    pub(super) fn from_socket(socket: Socket) -> Self {
        Self {
            socket: BufReader::new(socket),
            seq: 0,
        }
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let request = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        writeln!(self.socket.get_mut(), "{request}")?;
        loop {
            let response = message(&mut self.socket)?;
            if response.get("method").is_some() {
                continue;
            }
            ensure!(
                response["id"] == self.seq && response["jsonrpc"] == "2.0",
                "Invalid ADM control response"
            );
            if let Some(error) = response["error"]["message"].as_str() {
                bail!("ADM {method}: {error}");
            }
            return response.get("result").cloned().context("Missing ADM result");
        }
    }
}

pub(super) fn message(input: &mut impl BufRead) -> Result<Value> {
    let mut bytes = Vec::new();
    input.take(MAX_JSON + 1).read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.last() == Some(&b'\n') && bytes.len() <= MAX_JSON as usize,
        "Invalid desktop message framing"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
