//! Experimental Linux Wayland CPU/offscreen browser. Sandbox settings remain on;
//! this module is not a claim of a completed runtime sandbox/performance audit.
mod accessibility;
mod arguments;
mod automation;
mod bridge;
mod clipboard_shuttle;
pub(crate) mod codec;
mod context_menu;
mod devtools;
mod favicon;
mod files;
mod pane;
mod policy;
mod perf;
mod popup;
mod profile_reset;
mod surface;
pub(crate) mod worker;
use cef::{ImplBrowser, ImplBrowserHost, ImplRequestContext};
pub use pane::{BrowserEvent, BrowserOptions, BrowserPane};
pub use policy::profile_path;
pub(crate) use profile_reset::active_path as active_profile_path;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Page {
    workspace: String,
    browser: cef::Browser,
    shared: Arc<bridge::Callbacks>,
}
struct WorkspaceContext {
    workspace: String,
    disconnect: Disconnect,
    context: cef::RequestContext,
    ready: Arc<AtomicBool>,
    created: Instant,
}

enum Disconnect {
    Idle,
    WaitingForPages,
    ClosingPool(Arc<AtomicBool>),
}

impl Disconnect {
    fn allows_page(&self) -> bool {
        matches!(self, Self::Idle)
    }

    fn request(&mut self) {
        if self.allows_page() {
            *self = Self::WaitingForPages;
        }
    }

    fn pump(&mut self, has_pages: bool) -> Option<Arc<AtomicBool>> {
        match self {
            Self::WaitingForPages if !has_pages => {
                let done = Arc::new(AtomicBool::new(false));
                *self = Self::ClosingPool(done.clone());
                return Some(done);
            }
            Self::ClosingPool(done) if done.load(Ordering::Acquire) => *self = Self::Idle,
            _ => {}
        }
        None
    }
}

struct State {
    _app: Option<cef::App>,
    resources: PathBuf,
    subprocess: PathBuf,
    engine_initialized: bool,
    engine_failure: Option<String>,
    pump_count: u64,
    last_readiness_warning: Instant,
    ready: Arc<bridge::Callbacks>,
    contexts: HashMap<PathBuf, WorkspaceContext>,
    pages: Vec<Page>,
    clearing: Option<String>,
    root: PathBuf,
}
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    // OnAfterCreated runs inside the CEF pump while STATE is borrowed.
    static CREATED_POPUPS: RefCell<Vec<Page>> = const { RefCell::new(Vec::new()) };
    static CLIPBOARD: RefCell<ClipboardRuntime> = RefCell::new(ClipboardRuntime::default());
}
#[derive(Default)]
struct ClipboardRuntime {
    attempted: bool,
    shutting_down: bool,
    coordinator: Option<clipboard_shuttle::Coordinator>,
    failure: Option<clipboard_shuttle::Failure>,
}
static REGISTERED: AtomicBool = AtomicBool::new(false);

fn safe_environment() -> anyhow::Result<()> {
    anyhow::ensure!(
        !std::fs::read_to_string("/proc/self/status")?
            .lines()
            .any(|l| l.starts_with("Uid:\t0\t")),
        "CEF must not run as root"
    );
    anyhow::ensure!(
        !std::env::var_os("CHROME_DEVEL_SANDBOX").is_some_and(|v| v.is_empty()),
        "empty CHROME_DEVEL_SANDBOX disables sandbox"
    );
    Ok(())
}
/// Receives full argv including argv[0], as does the app CLI. Invalid sandbox flags
/// are rejected even without a helper type, before normal CLI handling.
pub fn execute_helper(args: &[String]) -> Option<i32> {
    let invocation = match arguments::classify_argv(args) {
        Ok(v) => v,
        Err(error) => {
            eprintln!("browser helper rejected: {error}");
            return Some(2);
        }
    };
    if !matches!(invocation, arguments::Invocation::Helper) {
        return None;
    }
    if let Err(error) = safe_environment() {
        eprintln!("{error}");
        return Some(2);
    }
    let mut app = bridge::application(Arc::new(bridge::Callbacks::default()));
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let args = cef::args::Args::new();
    let exit = cef::execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    Some(if exit >= 0 { exit } else { 2 })
}

pub struct Runtime {
    active: bool,
    // CEF initialization, pumping and shutdown must stay on the same thread.
    _foreground: std::marker::PhantomData<std::rc::Rc<()>>,
}
/// All pane profile roots must be under HERDR_BROWSER_PROFILE_ROOT. When unset,
/// use the isolated app home/browser-profiles (the same root supplied by the UI).
/// Registers configuration only. CEF is initialized lazily for the first local
/// page, never for an exclusively remote/no-pane session. Once started, CEF has
/// process-global services: this is not a full per-workspace engine-egress audit.
pub fn initialize() -> anyhow::Result<Runtime> {
    anyhow::ensure!(
        std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("WAYLAND_SOCKET").is_some(),
        "browser requires native Wayland"
    );
    let root = std::env::var_os("HERDR_BROWSER_PROFILE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::mods::app_dir().join("browser-profiles"));
    initialize_at(root)
}

// OSR uses headless Ozone. Only the GPUI desktop above needs a Wayland display.
fn initialize_at(root: PathBuf) -> anyhow::Result<Runtime> {
    safe_environment()?;
    anyhow::ensure!(
        !REGISTERED.swap(true, Ordering::AcqRel),
        "browser runtime may be registered only once per process"
    );
    std::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let resources = std::env::var_os("HERDR_BROWSER_RUNTIME")
        .or_else(|| std::env::var_os("CEF_PATH"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("set HERDR_BROWSER_RUNTIME to the staged CEF resources"))?
        .canonicalize()?;
    anyhow::ensure!(
        std::fs::symlink_metadata(resources.join("chrome-sandbox")).is_err(),
        "CEF execution stage must omit the downloaded sibling chrome-sandbox; use the installed root-owned helper"
    );
    let subprocess = std::env::current_exe()?;
    let ready = Arc::new(bridge::Callbacks::default());
    STATE.with_borrow_mut(|state| {
        *state = Some(State {
            _app: None,
            resources,
            subprocess,
            engine_initialized: false,
            engine_failure: None,
            pump_count: 0,
            last_readiness_warning: Instant::now(),
            ready,
            contexts: HashMap::new(),
            pages: Vec::new(),
            clearing: None,
            root,
        })
    });
    Ok(Runtime {
        active: true,
        _foreground: std::marker::PhantomData,
    })
}
impl State {
    /// Called only after the remote gate. No CEF API/object construction runs at
    /// registration or during remote-only/no-pane startup.
    fn ensure_initialized(&mut self) -> anyhow::Result<()> {
        if self.engine_initialized {
            return Ok(());
        }
        if let Some(error) = &self.engine_failure {
            anyhow::bail!("{error}");
        }
        safe_environment()?;
        tracing::info!(resources = %self.resources.display(), subprocess = %self.subprocess.display(), "initializing native browser engine for first local pane");
        let mut app = bridge::application(self.ready.clone());
        let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
        let args = cef::args::Args::new();
        let settings = cef::Settings {
            no_sandbox: 0,
            windowless_rendering_enabled: 1,
            external_message_pump: 1,
            root_cache_path: self.root.to_string_lossy().as_ref().into(),
            browser_subprocess_path: self.subprocess.to_string_lossy().as_ref().into(),
            resources_dir_path: self.resources.to_string_lossy().as_ref().into(),
            locales_dir_path: self
                .resources
                .join("locales")
                .to_string_lossy()
                .as_ref()
                .into(),
            ..Default::default()
        };
        if cef::initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        ) != 1
        {
            let error = "CEF initialization failed; verify the staged runtime and installed sandbox helper. Sandbox remains required.";
            tracing::error!("{error}");
            self.engine_failure = Some(error.into());
            anyhow::bail!(error);
        }
        self._app = Some(app);
        self.engine_initialized = true;
        tracing::info!(
            ready = self.ready.ready.load(Ordering::Acquire),
            "CEF initialize returned successfully"
        );
        Ok(())
    }
}

fn register_popup(workspace: String, browser: cef::Browser, shared: Arc<bridge::Callbacks>) {
    CREATED_POPUPS.with_borrow_mut(|pages| pages.push(Page { workspace, browser, shared }));
}

fn pump_engine() -> bool {
    STATE.with_borrow_mut(|state| {
        if let Some(state) = state {
            if !state.engine_initialized {
                return false;
            }
            state.pump_count += 1;
            if state.pump_count == 1 {
                tracing::info!("native browser foreground pump started");
            }
            cef::do_message_loop_work();
            CREATED_POPUPS.with_borrow_mut(|pages| state.pages.append(pages));
            if !state.ready.ready.load(Ordering::Acquire)
                && state.last_readiness_warning.elapsed() >= Duration::from_secs(5)
            {
                tracing::warn!(
                    pumps = state.pump_count,
                    "CEF still waiting for on_context_initialized; page creation deferred"
                );
                state.last_readiness_warning = Instant::now();
            }
            state
                .pages
                .retain(|p| !p.shared.closed.load(Ordering::Acquire));
            // Even hidden pages can open connections until OnBeforeClose.
            for (profile, owner) in &mut state.contexts {
                if !owner.ready.load(Ordering::Acquire) { continue; }
                let clearing = state.clearing.as_ref() == Some(&owner.workspace);
                let has_pages = state.pages.iter().any(|page| {
                    if clearing { page.shared.profile.get() == Some(profile) } else { page.workspace == owner.workspace }
                });
                if let Some(done) = owner.disconnect.pump(has_pages) {
                    owner.context.close_all_connections(Some(&mut bridge::Disconnected::new(done)));
                }
            }
            state.ready.ready.load(Ordering::Acquire)
        } else { false }
    })
}

fn pump() {
    // The helper must not initialize CEF in a remote/no-page session. Its CEF
    // callbacks touch mailboxes only; advance outside the runtime state borrow.
    if pump_engine() {
        popup::prune();
        CLIPBOARD.with_borrow_mut(|state| {
            if !state.attempted && !state.shutting_down {
                state.attempted = true;
                match clipboard_shuttle::Coordinator::new(Instant::now()) {
                    Ok(actor) => state.coordinator = Some(actor),
                    Err(error) => state.failure = Some(error),
                }
            }
            if let Some(actor) = &mut state.coordinator { actor.tick(Instant::now()); }
        });
    }
}
pub(super) fn clipboard_status() -> Option<clipboard_shuttle::Status> {
    CLIPBOARD.with_borrow(|state| state.coordinator.as_ref().map(|actor| actor.status()))
}
pub(super) fn clipboard_available() -> bool {
    use clipboard_shuttle::Status;
    matches!(clipboard_status(), Some(Status::Idle | Status::SeedPending(_) | Status::ReadyForSource(_)
        | Status::WaitingResult(_) | Status::AbandonedDraining(_) | Status::Complete { .. }))
}
pub(super) fn clipboard_busy() -> bool {
    CLIPBOARD.with_borrow(|state| state.coordinator.as_ref().is_some_and(|actor| actor.is_busy()))
}
pub(super) fn begin_clipboard(owner: clipboard_shuttle::OwnerStamp, browser: &cef::Browser,
    operation: clipboard_shuttle::Operation, text: Option<String>) -> Result<clipboard_shuttle::TransactionId, clipboard_shuttle::Failure> {
    CLIPBOARD.with_borrow_mut(|state| {
        let error = state.failure.unwrap_or(clipboard_shuttle::Failure::NotReady);
        let actor = state.coordinator.as_mut().ok_or(error)?;
        if operation == clipboard_shuttle::Operation::Paste {
            actor.begin_paste(owner, browser, text, Instant::now())
        } else { actor.begin_copy_cut(owner, browser, operation, Instant::now()) }
    })
}
pub(super) fn dispatch_clipboard(id: clipboard_shuttle::TransactionId, owner: clipboard_shuttle::OwnerStamp,
    browser: &cef::Browser) -> Result<(), clipboard_shuttle::Failure> {
    CLIPBOARD.with_borrow_mut(|state| state.coordinator.as_mut()
        .ok_or(clipboard_shuttle::Failure::NotReady)?.dispatch_source(id, owner, browser, Instant::now()))
}
pub(super) fn cancel_clipboard(id: clipboard_shuttle::TransactionId) {
    CLIPBOARD.with_borrow_mut(|state| { if let Some(actor) = &mut state.coordinator { actor.cancel(id); } });
}
pub(super) fn take_clipboard(id: clipboard_shuttle::TransactionId) -> Option<clipboard_shuttle::Completion> {
    CLIPBOARD.with_borrow_mut(|state| state.coordinator.as_mut()?.take_completion(id))
}
pub fn install(cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
            cx.update(|_| pump());
        }
    })
    .detach();
}
impl Runtime {
    pub fn shutdown(&mut self) {
        if !self.active {
            return;
        }
        CLIPBOARD.with_borrow_mut(|state| {
            state.shutting_down = true;
            if let Some(actor) = &mut state.coordinator { actor.shutdown(); }
        });
        STATE.with_borrow(|state| {
            if let Some(state) = state {
                for page in &state.pages {
                    page.shared.closing.store(true, Ordering::Release);
                    page.shared.close_files();
                    page.shared.mailbox.close();
                    if let Some(host) = page.browser.host() {
                        host.close_browser(1);
                    }
                }
            }
        });
        let started = Instant::now();
        loop {
            pump();
            if STATE.with_borrow(|s| s.as_ref().is_none_or(|s| {
                s.pages.is_empty() && s.contexts.values().all(|owner| owner.disconnect.allows_page())
            }))
                && clipboard_shuttle::outstanding_helper_count() == 0
                && CLIPBOARD.with_borrow(|state| state.coordinator.as_ref().is_none_or(|actor| actor.closing_count() == 0)) {
                break;
            }
            if started.elapsed() > Duration::from_secs(10) {
                // Never invoke unsafe CEF shutdown while browsers remain alive.
                tracing::error!("CEF close timed out; withholding shutdown");
                self.active = false;
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Release helper browser/context references before engine shutdown.
        CLIPBOARD.with_borrow_mut(|state| { state.coordinator.take(); });
        let initialized = STATE
            .with_borrow_mut(|state| state.take().is_some_and(|state| state.engine_initialized));
        if initialized {
            cef::shutdown();
            tracing::info!("native browser engine shut down cleanly");
        }
        self.active = false;
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Closing a browser is asynchronous. A new owner must wait for both
/// OnBeforeClose (the pump removes those pages) and the connection pool.
pub fn disconnect(workspace: &str) {
    STATE.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        for owner in state.contexts.values_mut().filter(|owner| owner.workspace == workspace) {
            // A context that hasn't initialized yet has never hosted a page.
            if owner.ready.load(Ordering::Acquire) {
                owner.disconnect.request();
            }
        }
    });
}

pub(crate) fn profile_clearing(workspace: &str) -> bool {
    STATE.with_borrow(|state| state.as_ref().and_then(|s| s.clearing.as_deref()) == Some(workspace))
}

pub(crate) struct ClearProfile {
    workspace: String,
    key: PathBuf,
    disk: Arc<profile_reset::ProfileReset>,
}

impl ClearProfile {
    pub(crate) fn prepare(root: &std::path::Path, workspace: &str, core: &str) -> anyhow::Result<Self> {
        let disk = Arc::new(profile_reset::ProfileReset::open(root, workspace, core)?);
        let key = disk.root_path()?.join(disk.target()?);
        Ok(Self { workspace: workspace.into(), key, disk })
    }

    pub(crate) fn start(self) -> anyhow::Result<DrainingProfile> {
        STATE.with_borrow_mut(|state| {
            let state = state.as_mut().ok_or_else(|| anyhow::anyhow!("Browser runtime is unavailable"))?;
            anyhow::ensure!(state.clearing.is_none(), "A browser profile is already being cleared");
            self.disk.verify_owner()?;
            anyhow::ensure!(self.key.parent() == Some(self.disk.root_path()?.as_path())
                && self.key.file_name() == self.disk.target()?.file_name()
                && self.key.starts_with(&state.root), "The workspace browser profile changed");
            // Obtain CEF's profile-root singleton before touching disk, even if
            // the UI has not yet opened a page in this process.
            state.ensure_initialized()?;
            if let Some(owner) = state.contexts.get_mut(&self.key) {
                owner.disconnect.request();
            }
            state.clearing = Some(self.workspace.clone());
            Ok(DrainingProfile(self, std::marker::PhantomData))
        })
    }
}

pub(crate) struct DrainingProfile(ClearProfile, std::marker::PhantomData<std::rc::Rc<()>>);

impl DrainingProfile {
    pub(crate) fn release_context(&self) -> bool {
        STATE.with_borrow_mut(|state| {
            let Some(state) = state else { return false };
            let key = &self.0.key;
            if state.pages.iter().any(|page| page.shared.profile.get() == Some(key))
                || state.contexts.get(key).is_some_and(|owner| !owner.disconnect.allows_page())
            {
                return false;
            }
            state.contexts.remove(key);
            true
        })
    }

    pub(crate) async fn clear_disk(&self, executor: &gpui::BackgroundExecutor) -> std::io::Result<()> {
        let (disk, key) = (self.0.disk.clone(), self.0.key.clone());
        executor.spawn(async move { disk.clear(&key) }).await
    }
}

impl Drop for DrainingProfile {
    fn drop(&mut self) {
        STATE.with_borrow_mut(|state| {
            if let Some(state) = state { state.clearing = None; }
        });
    }
}

pub(crate) fn web_origin(raw: &str) -> anyhow::Result<String> {
    anyhow::ensure!(raw.len() <= 8192 && !raw.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\'), "Invalid browser URL");
    let url = gpui::http_client::Url::parse(raw)?;
    anyhow::ensure!(matches!(url.scheme(), "https" | "http") && raw.starts_with(&format!("{}://",url.scheme())) && url.has_host() && url.username().is_empty() && url.password().is_none(), "Expected HTTP(S) URL without credentials");
    Ok(url.origin().ascii_serialization())
}

fn memory_key(pane: &str) -> PathBuf {
    policy::profile_path(std::path::Path::new("memory"), pane)
}

fn release_memory_context(pane: &str) {
    STATE.with_borrow_mut(|state| {
        if let Some(state) = state { state.contexts.remove(&memory_key(pane)); }
    });
}

fn create_page(
    options: &BrowserOptions,
    shared: Arc<bridge::Callbacks>,
    url: &str,
) -> anyhow::Result<Option<cef::Browser>> {
    anyhow::ensure!(
        policy::local_allowed(options.remote),
        "Remote browser route unavailable. Open this pane in a local workspace or configure a verified remote route."
    );
    STATE.with_borrow_mut(|state| {
        let state = state
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("browser runtime not initialized"))?;
        let memory = options.tabs.ephemeral;
        if !memory && state.clearing.as_ref() == Some(&options.workspace) {
            return Ok(None);
        }
        std::fs::create_dir_all(&options.profile_root)?;
        let root = options.profile_root.canonicalize()?;
        anyhow::ensure!(
            root.starts_with(&state.root),
            "profile_root must be inside {}",
            state.root.display()
        );
        state.ensure_initialized()?;
        // Yield to the foreground CEF loop at least once after lazy startup;
        // successful CefInitialize alone is not the custom context's readiness.
        if !state.ready.ready.load(Ordering::Acquire) || state.pump_count == 0 {
            return Ok(None);
        }
        if state.clearing.as_ref() != Some(&options.workspace) && state.contexts.values().any(|owner| {
            owner.workspace == options.workspace && !owner.disconnect.allows_page()
        }) {
            return Ok(None);
        }
        let path = if memory { memory_key(&options.pane) } else { active_profile_path(&root, &options.workspace)? };
        if state.contexts.get(&path).is_some_and(|owner| !owner.disconnect.allows_page()) {
            return Ok(None);
        }
        if !state.contexts.contains_key(&path) {
            let mut settings = cef::RequestContextSettings::default();
            if !memory {
                std::fs::create_dir_all(&path)?;
                anyhow::ensure!(path.canonicalize()? == path, "workspace profile must not be a symlink");
                settings.cache_path = path.to_string_lossy().as_ref().into();
                settings.persist_session_cookies = 1;
            }
            tracing::info!(workspace = %options.workspace, memory, "creating local browser request context");
            let ready = Arc::new(AtomicBool::new(false));
            let mut handler = bridge::WorkspaceContext::new(ready.clone());
            let context = cef::request_context_create_context(Some(&settings), Some(&mut handler))
                .ok_or_else(|| anyhow::anyhow!("cannot create isolated workspace context"))?;
            state.contexts.insert(path.clone(), WorkspaceContext {
                workspace: options.workspace.clone(),
                disconnect: Disconnect::Idle,
                context,
                ready,
                created: Instant::now(),
            });
            // Initialization posts work to CEF. Do not attempt CreateBrowserSync
            // in the same tick, even if a callback happened synchronously.
            return Ok(None);
        }
        let workspace = state.contexts.get_mut(&path).unwrap();
        if !workspace.ready.load(Ordering::Acquire) {
            anyhow::ensure!(workspace.created.elapsed() < Duration::from_secs(20), "Workspace browser context initialization timed out. Check the staged CEF runtime/profile permissions and reopen this pane. Global context fallback is disabled.");
            return Ok(None);
        }
        workspace.context.set_content_setting(None, None,
            cef::ContentSettingTypes::CLIPBOARD_READ_WRITE, cef::ContentSettingValues::BLOCK);
        let ui_thread = cef::currently_on(cef::ThreadId::UI);
        tracing::info!(workspace = %options.workspace, pane = %options.pane, origin = %policy::diagnostic_origin(url), ui_thread, "creating windowless CEF page with initialized workspace context");
        anyhow::ensure!(ui_thread == 1, "CEF page creation requires its initialization/UI thread");
        anyhow::ensure!(shared.profile.get_or_init(|| path.clone()) == &path, "Page profile changed during creation");
        let browser = bridge::create(shared.clone(), url, &mut workspace.context)
            .ok_or_else(|| anyhow::anyhow!("CEF page creation failed"))?;
        tracing::info!(pane = %options.pane, "windowless CEF page created");
        state.pages.push(Page {
            workspace: options.workspace.clone(),
            browser: browser.clone(),
            shared,
        });
        Ok(Some(browser))
    })
}

#[cfg(test)]
mod disconnect_tests {
    use super::*;

    #[test]
    fn empty_workspace_drains_once_per_owner() {
        let mut drain = Disconnect::Idle;
        assert!(drain.pump(false).is_none());
        for _ in 0..2 {
            drain.request();
            let done = drain.pump(false).expect("pages already removed");
            assert!(!done.load(Ordering::Acquire));
            assert!(!drain.allows_page());
            done.store(true, Ordering::Release);
            assert!(drain.pump(false).is_none());
            assert!(drain.allows_page());
        }
    }

    #[test]
    fn pump_waits_for_pages_then_pool_callback() {
        let mut drain = Disconnect::Idle;
        assert!(drain.allows_page());
        drain.request();
        assert!(!drain.allows_page());
        // The visible page closes first; the hidden page still owns the pool.
        assert!(drain.pump(true).is_none());
        assert!(!drain.allows_page());
        let done = drain.pump(false).expect("close pool without a new owner");
        drain.request();
        assert!(drain.pump(false).is_none());
        assert!(!drain.allows_page());
        done.store(true, Ordering::Release);
        assert!(drain.pump(false).is_none());
        assert!(drain.allows_page());
    }
}
