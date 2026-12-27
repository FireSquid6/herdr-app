use crate::{engine::on_browser_thread, page};
use browser_surface::{
    Handle, ToHelper, ToRenderer, VERSION,
    channel::{Channel, Listener},
    handle,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::DirBuilder,
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
};

struct Binding {
    browser: i32,
    target: String,
    pane: String,
    host: String,
    generation: u64,
    channel: Option<Arc<Channel>>,
}

thread_local! {
    static HELPER: RefCell<String> = RefCell::default();
    static BINDINGS: RefCell<HashMap<Handle, Binding>> = RefCell::default();
}

pub struct Server {
    helper: String,
    path: PathBuf,
    listener: Arc<Listener>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Server {
    pub fn start() -> io::Result<Self> {
        let directory = handle::directory().ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
        match DirBuilder::new().mode(0o700).create(&directory) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let status = std::fs::symlink_metadata(&directory)?;
        if !status.is_dir() || status.uid() != unsafe { libc::geteuid() } || status.mode() & 0o077 != 0 {
            return Err(io::Error::other(format!("{} is not private", directory.display())));
        }
        let turn = std::fs::File::open(&directory)?;
        turn.lock()?;
        sweep(&directory);
        let helper = handle::new_helper()?;
        let path = handle::socket_of(&helper).ok_or_else(|| io::Error::other("no socket path"))?;
        let listener = Listener::bind(&path)?;
        HELPER.set(helper.clone());
        Ok(Self { helper, path, listener: Arc::new(listener) })
    }

    pub fn helper(&self) -> &str {
        &self.helper
    }

    pub fn serve(&self) {
        let listener = self.listener.clone();
        std::thread::spawn(move || {
            while let Ok(channel) = listener.accept() {
                std::thread::spawn(move || converse(channel));
            }
        });
    }
}

fn sweep(directory: &Path) {
    for path in std::fs::read_dir(directory).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if Channel::connect(&path).is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn converse(channel: Channel) {
    let channel = Arc::new(channel);
    let mut buffer = Vec::new();
    let Ok(Some((ToHelper::Hello { version: VERSION, handle, pane, generation, surface, geometry }, None))) = channel.receive(&mut buffer) else { return };
    let Ok(handle) = handle.parse::<Handle>() else { return };
    if !geometry.valid() {
        return;
    }
    let (sender, admitted) = std::sync::mpsc::channel();
    {
        let channel = channel.clone();
        let handle = handle.clone();
        on_browser_thread(move || {
            let browser = claim(&handle, &pane, generation, &channel);
            let admitted = browser.filter(|_| channel.send(&ToRenderer::Welcome { version: VERSION }, None).is_ok());
            let _ = sender.send(admitted.filter(|browser| page::attach(*browser, channel, surface, geometry)));
        });
    }
    let Ok(Some(browser)) = admitted.recv() else { return channel.close() };
    while let Ok(Some((message, None))) = channel.receive::<ToHelper>(&mut buffer) {
        if !message.valid() || matches!(message, ToHelper::Hello { .. }) {
            break;
        }
        let channel = channel.clone();
        let handle = handle.clone();
        on_browser_thread(move || {
            if holds(&handle, &channel) {
                page::receive(browser, message);
            }
        });
    }
    channel.close();
    on_browser_thread(move || {
        page::detach(browser, &channel);
        BINDINGS.with_borrow_mut(|bindings| {
            if let Some(binding) = bindings.get_mut(&handle).filter(|binding| binding.channel.as_ref().is_some_and(|current| Arc::ptr_eq(current, &channel))) {
                binding.channel = None;
            }
        });
    });
}

fn claim(handle: &Handle, pane: &str, generation: u64, channel: &Arc<Channel>) -> Option<i32> {
    BINDINGS.with_borrow_mut(|bindings| {
        let binding = bindings.get_mut(handle).filter(|binding| binding.pane == pane && binding.generation == generation)?;
        if let Some(before) = binding.channel.replace(channel.clone()) {
            before.close();
        }
        Some(binding.browser)
    })
}

fn holds(handle: &Handle, channel: &Arc<Channel>) -> bool {
    BINDINGS.with_borrow(|bindings| bindings.get(handle).and_then(|binding| binding.channel.as_ref()).is_some_and(|current| Arc::ptr_eq(current, channel)))
}

pub fn bind(target: &str, pane: String, host: String, generation: u64) -> Result<Handle, String> {
    let browser = page::find(target).ok_or("no such tab")?;
    if pane.is_empty() || pane.len() > 64 {
        return Err("invalid pane".into());
    }
    let stale = BINDINGS.with_borrow(|bindings| bindings.values().any(|binding| binding.pane == pane && binding.host == host && binding.generation >= generation));
    if stale {
        return Err("this pane already has a newer view".into());
    }
    retire(|binding| (binding.pane == pane && binding.host == host) || binding.target == target);
    let handle = handle::issue(&HELPER.with_borrow(String::clone)).map_err(|error| error.to_string())?;
    let binding = Binding { browser, target: target.to_owned(), pane, host, generation, channel: None };
    BINDINGS.with_borrow_mut(|bindings| bindings.insert(handle.clone(), binding));
    Ok(handle)
}

fn retire(gone: impl Fn(&Binding) -> bool) {
    let retired: Vec<Binding> = BINDINGS.with_borrow_mut(|bindings| bindings.extract_if(|_, binding| gone(binding)).map(|(_, binding)| binding).collect());
    for Binding { browser, channel, .. } in retired {
        if let Some(channel) = channel {
            channel.close();
            page::detach(browser, &channel);
        }
    }
}

pub fn revoke(handle: &str) {
    if let Ok(handle) = handle.parse::<Handle>()
        && let Some(binding) = BINDINGS.with_borrow_mut(|bindings| bindings.remove(&handle))
        && let Some(channel) = binding.channel
    {
        channel.close();
        page::detach(binding.browser, &channel);
    }
}

pub fn attached(handle: &str) -> bool {
    handle.parse::<Handle>().is_ok_and(|handle| BINDINGS.with_borrow(|bindings| bindings.get(&handle).is_some_and(|binding| binding.channel.is_some())))
}

pub fn revoke_target(target: &str) {
    retire(|binding| binding.target == target);
}

pub fn revoke_all() {
    retire(|_| true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sockets_nobody_listens_on_are_swept() {
        let directory = std::env::temp_dir().join(format!("herdr-cef-sweep-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let (dead, live) = (directory.join("dead"), directory.join("live"));
        drop(Listener::bind(&dead).unwrap());
        let _listener = Listener::bind(&live).unwrap();
        sweep(&directory);
        let left = (dead.exists(), live.exists());
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(left, (false, true));
    }
}
