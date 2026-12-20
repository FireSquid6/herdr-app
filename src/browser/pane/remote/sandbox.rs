//! A routed tab has two private channels. Only the SOCKS adapter can poll Core;
//! the renderer exchanges metadata and raw BGRA frames with the viewer locally.
use super::{Local, Route, Update};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Weak, mpsc},
    time::Duration,
};

const NETWORK_LIMIT: usize = 240 * 1024;
const PAGE_LIMIT: usize = 4 * 1024 * 1024 + 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Page {
    child: Child,
    io: BufReader<UnixStream>,
}

fn pair() -> Result<(UnixStream, UnixStream)> {
    let (parent, child) = UnixStream::pair()?;
    parent.set_read_timeout(Some(TIMEOUT))?;
    parent.set_write_timeout(Some(TIMEOUT))?;
    Ok((parent, child))
}

fn command() -> Result<Command> {
    let runtime =
        fs::canonicalize(env::var_os("HERDR_BROWSER_RUNTIME").context("Missing CEF runtime")?)?;
    let mut cmd =
        Command::new(env::var_os("HERDR_BROWSER_BWRAP").unwrap_or_else(|| "/usr/bin/bwrap".into()));
    cmd.env_clear().args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/dev/shm",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/tmp/home",
        "--chdir",
        "/tmp/home",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    for path in [
        "/lib64",
        "/lib",
        "/nix/store",
        "/etc/fonts",
        "/etc/ssl/certs/ca-certificates.crt",
        "/opt/google/chrome/chrome-sandbox",
    ] {
        if Path::new(path).exists() {
            cmd.args(["--ro-bind", path, path]);
        }
    }
    cmd.arg("--ro-bind")
        .arg(env::current_exe()?)
        .arg("/app/herdr-app")
        .arg("--ro-bind")
        .arg(&runtime)
        .arg("/app/cef");
    for (key, value) in [
        ("HOME", "/tmp/home"),
        ("PATH", "/usr/bin"),
        ("HERDR_APP_HOME", "/tmp/home/app"),
        ("HERDR_BROWSER_RUNTIME", "/app/cef"),
        ("HERDR_BROWSER_WORKER_MODE", "1"),
        ("HERDR_BROWSER_LOCAL_RENDER", "1"),
    ] {
        cmd.args(["--setenv", key, value]);
    }
    for key in ["CHROME_DEVEL_SANDBOX", "FONTCONFIG_FILE"] {
        if let Some(value) = env::var_os(key) {
            cmd.args(["--setenv", key]).arg(value);
        }
    }
    let mut libraries = vec![PathBuf::from("/app/cef")];
    if let Some(paths) = env::var_os("LD_LIBRARY_PATH") {
        libraries.extend(env::split_paths(&paths).filter(|p| p.starts_with("/nix/store")));
    }
    cmd.args(["--setenv", "LD_LIBRARY_PATH"])
        .arg(env::join_paths(libraries)?);
    Ok(cmd)
}

impl Page {
    pub(super) fn launch() -> Result<(Self, UnixStream)> {
        let (page, renderer) = pair()?;
        let (network, adapter) = pair()?;
        let mut script = tempfile::tempfile()?;
        script.write_all(include_bytes!("../../adapter.py"))?;
        script.rewind()?;
        let python =
            env::var_os("HERDR_BROWSER_PYTHON").unwrap_or_else(|| "/usr/bin/python3".into());
        let mut cmd = command()?;

        let fds = [script.as_raw_fd(), adapter.as_raw_fd()];
        cmd.arg("--ro-bind-data")
            .arg(fds[0].to_string())
            .args(["/app/adapter.py", "--"])
            .arg(python)
            .args(["-I", "-B", "/app/adapter.py"])
            .arg(fds[1].to_string())
            .arg(fs::read_link("/proc/self/ns/net")?)
            .stdin(OwnedFd::from(renderer.try_clone()?))
            .stdout(OwnedFd::from(renderer))
            .stderr(Stdio::null());
        // Only in the forked child: no inherited display, Core, or Internet descriptors.
        // These syscalls don't allocate or acquire process locks. Both files live through spawn.
        unsafe {
            cmd.pre_exec(move || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                for fd in fds {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .context("Cannot start isolated browser; check Bubblewrap and Linux namespaces")?;
        Ok((
            Self {
                child,
                io: BufReader::new(page),
            },
            network,
        ))
    }

    pub(super) fn serve(
        mut self,
        destination: &str,
        incoming: mpsc::Receiver<Local>,
        owner: Weak<mpsc::Sender<Local>>,
        replies: &mpsc::Sender<Result<Update>>,
    ) -> Result<()> {
        for command in incoming {
            if owner.strong_count() == 0 {
                break;
            }
            let request = match command {
                Local::Stop => break,
                Local::Hide => {
                    let hide = json!({"op":"poll","width":2,"height":2,"hidden":true});
                    self.exchange(&hide, destination)?;
                    continue;
                }
                Local::Request(request) => request,
            };
            let update = self.exchange(&request, destination)?;
            if request["automation"] != "cancel" && replies.send(Ok(update)).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn exchange(&mut self, request: &Value, destination: &str) -> Result<Update> {
        send(self.io.get_mut(), request, 256 * 1024)?;
        let reply = receive(&mut self.io, PAGE_LIMIT).context(
            "Local browser stopped; check the Chromium sandbox, Bubblewrap and Python runtime",
        )?;
        if let Some(error) = reply["error"].as_str() {
            anyhow::bail!("{error}");
        }
        Update::decode(reply, &mut self.io, destination)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // Bubblewrap's private PID namespace owns the adapter and every CEF helper.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn receive(input: &mut impl BufRead, limit: usize) -> Result<Value> {
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.last() == Some(&b'\n'),
        "Missing or oversized browser message"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

fn send(output: &mut UnixStream, message: &Value, limit: usize) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    ensure!(bytes.len() <= limit, "Oversized browser message");
    bytes.push(b'\n');
    output.write_all(&bytes)?;
    Ok(())
}

pub(super) fn relay(route: &Route, session: &str, socket: UnixStream) -> Result<()> {
    let mut io = BufReader::new(socket);
    loop {
        let request = receive(&mut io, NETWORK_LIMIT)?;
        ensure!(
            request["op"] == "poll" && request["events"].is_array(),
            "Invalid adapter poll"
        );
        let reply = route.exchange(session, request)?;
        ensure!(reply["events"].is_array(), "Invalid browser tunnel reply");
        send(io.get_mut(), &reply, NETWORK_LIMIT)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_lines_preserve_binary_data() -> Result<()> {
        let mut input = &b"{}\n\0\n\xff"[..];
        assert_eq!(receive(&mut input, 2)?, serde_json::json!({}));
        assert_eq!(input, b"\0\n\xff");
        assert!(receive(&mut &b"{}\n"[..], 1).is_err());
        assert!(receive(&mut &b"{}"[..], 2).is_err());
        Ok(())
    }
}
