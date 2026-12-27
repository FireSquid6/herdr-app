use crate::{arguments, control, handlers, surfaces};
use cef::{CefString, ImplCommandLine, ImplPreferenceManager, ImplTask, ImplValue, Task, WrapTask, rc::Rc as _};
use serde_json::{Value, json};
use std::{
    fs::DirBuilder,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub profile: PathBuf,
    pub runtime: PathBuf,
    pub port: u16,
    pub socks: Option<u16>,
    pub gpu: bool,
}

impl Options {
    fn parse(arguments: &[String]) -> Result<Self, String> {
        let mut options = Self {
            profile: PathBuf::new(),
            runtime: std::env::var_os("HERDR_CEF_RUNTIME").map(PathBuf::from).or_else(|| option_env!("HERDR_CEF_BUILT_WITH").map(PathBuf::from)).unwrap_or_default(),
            port: 0,
            socks: None,
            gpu: true,
        };
        for argument in arguments {
            let (name, value) = argument.split_once('=').unwrap_or((argument, ""));
            let port = || value.parse::<u16>().ok().filter(|port| *port >= 1024).ok_or_else(|| format!("invalid port: {argument}"));
            match name {
                "--user-data-dir" => options.profile = value.into(),
                "--runtime" => options.runtime = value.into(),
                "--remote-debugging-port" => options.port = port()?,
                "--socks" => options.socks = Some(port()?),
                "--software" if value.is_empty() => options.gpu = false,
                _ => return Err(format!("unknown argument: {argument}")),
            }
        }
        if !options.profile.is_absolute() || !options.runtime.is_absolute() || options.port == 0 {
            return Err("need absolute --user-data-dir and --runtime paths and --remote-debugging-port".into());
        }
        Ok(options)
    }
}

pub fn switches(options: &Options) -> Vec<(&'static str, String)> {
    let mut switches = vec![
        ("ozone-platform", "headless".into()),
        ("no-first-run", String::new()),
        ("no-default-browser-check", String::new()),
        ("disable-sync", String::new()),
        ("disable-background-networking", String::new()),
        ("disable-component-update", String::new()),
        ("disable-domain-reliability", String::new()),
        ("disable-breakpad", String::new()),
        ("disable-smooth-scrolling", String::new()),
        ("use-angle", "gl-egl".into()),
        ("password-store", "basic".into()),
        ("force-webrtc-ip-handling-policy", "disable_non_proxied_udp".into()),
    ];
    if !options.gpu {
        switches.push(("disable-gpu", String::new()));
    }
    if let Some(port) = options.socks {
        switches.extend([
            ("proxy-server", format!("socks5://127.0.0.1:{port}")),
            ("proxy-bypass-list", "<-loopback>".into()),
            ("host-resolver-rules", "MAP * ~NOTFOUND , EXCLUDE 127.0.0.1".into()),
            ("disable-quic", String::new()),
        ]);
    }
    switches
}

pub fn apply_switches(options: &Options, command: &mut cef::CommandLine) {
    for (name, value) in switches(options) {
        if value.is_empty() {
            command.append_switch(Some(&name.into()));
        } else {
            command.append_switch_with_value(Some(&name.into()), Some(&value.as_str().into()));
        }
    }
    let features = CefString::from("disable-features");
    let before = CefString::from(&command.switch_value(Some(&features))).to_string();
    let ours = "MediaRouter,DnsOverHttps,AsyncDns,OptimizationHints,Translate,AutofillServerCommunication";
    let all = if before.is_empty() { ours.to_owned() } else { format!("{before},{ours}") };
    command.append_switch_with_value(Some(&features), Some(&all.as_str().into()));
}

enum Preference {
    Flag(bool),
    Number(i32),
    Text(&'static str),
}

const PREFERENCES: &[(&str, Preference)] = &[
    ("credentials_enable_service", Preference::Flag(false)),
    ("profile.password_manager_enabled", Preference::Flag(false)),
    ("autofill.profile_enabled", Preference::Flag(false)),
    ("autofill.credit_card_enabled", Preference::Flag(false)),
    ("signin.allowed", Preference::Flag(false)),
    ("safebrowsing.enabled", Preference::Flag(false)),
    ("search.suggest_enabled", Preference::Flag(false)),
    ("alternate_error_pages.enabled", Preference::Flag(false)),
    ("net.network_prediction_options", Preference::Number(2)),
    ("webrtc.ip_handling_policy", Preference::Text("disable_non_proxied_udp")),
];

fn with_preferences(mut saved: Value) -> Value {
    for (name, wanted) in PREFERENCES {
        let mut place = &mut saved;
        for part in name.split('.') {
            if !place.is_object() {
                *place = json!({});
            }
            place = &mut place[part];
        }
        *place = match wanted {
            Preference::Flag(flag) => json!(flag),
            Preference::Number(number) => json!(number),
            Preference::Text(text) => json!(text),
        };
    }
    saved
}

fn write_preferences(folder: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let file = folder.join("Preferences");
    let saved = std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_else(|| json!({}));
    let next = folder.join("Preferences.herdr");
    std::fs::write(&next, with_preferences(saved).to_string())?;
    std::fs::rename(next, file)
}

pub fn check_preferences() -> Result<(), String> {
    let context = cef::request_context_get_global_context().ok_or("no browser context")?;
    for (name, wanted) in PREFERENCES {
        let Some(value) = context.preference(Some(&(*name).into())) else { continue };
        let kept = match wanted {
            Preference::Flag(flag) => (value.bool() != 0) == *flag,
            Preference::Number(number) => value.int() == *number,
            Preference::Text(text) => CefString::from(&value.string()).to_string() == *text,
        };
        if !kept {
            return Err(format!("the browser ignored the {name} setting"));
        }
    }
    Ok(())
}

fn use_own_graphics_driver(runtime: &Path) {
    let mesa = runtime.join("mesa");
    if !mesa.exists() {
        return;
    }
    let variables = [
        ("EGL_PLATFORM", PathBuf::from("surfaceless")),
        ("__EGL_VENDOR_LIBRARY_FILENAMES", mesa.join("share/glvnd/egl_vendor.d/50_mesa.json")),
        ("LIBGL_DRIVERS_PATH", mesa.join("lib/dri")),
        ("GBM_BACKENDS_PATH", mesa.join("lib/gbm")),
    ];
    for (name, value) in variables {
        unsafe { std::env::set_var(name, value) };
    }
}

cef::wrap_task! {
    struct Work { body: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>> }
    impl Task {
        fn execute(&self) {
            let body = self.body.lock().ok().and_then(|mut body| body.take());
            if let Some(body) = body {
                body();
            }
        }
    }
}

pub fn on_browser_thread(body: impl FnOnce() + Send + 'static) {
    let body: Box<dyn FnOnce() + Send> = Box::new(body);
    cef::post_task(cef::ThreadId::UI, Some(&mut Work::new(Arc::new(Mutex::new(Some(body))))));
}

fn check_environment(runtime: &Path) -> Result<(), String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err("the browser must not run as root".into());
    }
    if std::env::var_os("CHROME_DEVEL_SANDBOX").is_some_and(|value| value.is_empty()) {
        return Err("an empty CHROME_DEVEL_SANDBOX would disable the sandbox".into());
    }
    if std::fs::symlink_metadata(runtime.join("chrome-sandbox")).is_ok() {
        return Err("the CEF runtime must not carry its own chrome-sandbox".into());
    }
    if !runtime.join("libcef.so").exists() {
        return Err(format!("no CEF runtime in {}", runtime.display()));
    }
    Ok(())
}

fn subprocess() -> i32 {
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let arguments = cef::args::Args::new();
    let mut app = handlers::application(None);
    let code = cef::execute_process(Some(arguments.as_main_args()), Some(&mut app), std::ptr::null_mut());
    if code >= 0 { code } else { 2 }
}

fn browser(arguments: &[String]) -> Result<(), String> {
    let options = Options::parse(arguments)?;
    check_environment(&options.runtime)?;
    use_own_graphics_driver(&options.runtime);
    write_preferences(&options.profile.join("Default")).map_err(|error| format!("cannot write the profile: {error}"))?;
    let surfaces = surfaces::Server::start().map_err(|error| format!("cannot listen for Herdr windows: {error}"))?;
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let text = |path: &Path| CefString::from(path.to_string_lossy().as_ref());
    let settings = cef::Settings {
        no_sandbox: 0,
        windowless_rendering_enabled: 1,
        disable_signal_handlers: 1,
        root_cache_path: text(&options.profile),
        cache_path: text(&options.profile.join("Default")),
        browser_subprocess_path: text(&std::env::current_exe().map_err(|error| error.to_string())?),
        resources_dir_path: text(&options.runtime),
        locales_dir_path: text(&options.runtime.join("locales")),
        remote_debugging_port: options.port.into(),
        log_severity: cef::LogSeverity::ERROR,
        log_file: text(&options.profile.join("herdr-cef.log")),
        background_color: 0xffff_ffff,
        ..Default::default()
    };
    let program = std::env::args().next().unwrap_or_default();
    let own = cef::args::Args::from(cef::MainArgs { argc: 1, argv: Box::leak(Box::new([Box::leak(std::ffi::CString::new(program).map_err(|error| error.to_string())?.into_boxed_c_str()).as_ptr().cast_mut(), std::ptr::null_mut()])).as_mut_ptr() });
    let mut app = handlers::application(Some(handlers::Startup { options: options.clone(), helper: surfaces.helper().to_owned() }));
    if cef::initialize(Some(own.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
        return Err("the browser did not start. Another copy may be using this profile, or the sandbox helper is unavailable".into());
    }
    control::listen();
    surfaces.serve();
    cef::run_message_loop();
    crate::page::forget_all();
    drop(app);
    cef::shutdown();
    Ok(())
}

pub fn main() -> i32 {
    let arguments: Vec<String> = std::env::args().collect();
    match arguments::classify_argv(&arguments) {
        Ok(arguments::Invocation::Helper) => return subprocess(),
        Ok(arguments::Invocation::Browser) => {}
        Err(error) => {
            eprintln!("herdr-cef: {error}");
            return 2;
        }
    }
    match browser(&arguments[1..]) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("herdr-cef: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Options, String> {
        Options::parse(&arguments.iter().map(|argument| (*argument).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn only_known_arguments_reach_the_engine() {
        let good = ["--user-data-dir=/p", "--runtime=/r", "--remote-debugging-port=9000"];
        assert!(parse(&good).unwrap().socks.is_none());
        for extra in ["--load-extension=/x", "--proxy-server=direct://", "--socks=80", "--socks=x", "https://example.com"] {
            assert!(parse(&[&good[..], &[extra]].concat()).is_err(), "{extra}");
        }
        assert!(parse(&["--user-data-dir=relative", "--runtime=/r", "--remote-debugging-port=9000"]).is_err());
    }

    #[test]
    fn preferences_join_the_saved_ones() {
        let saved = with_preferences(json!({ "profile": { "name": "x", "password_manager_enabled": true }, "signin": 3 }));
        assert_eq!(saved["profile"], json!({ "name": "x", "password_manager_enabled": false }));
        assert_eq!(saved["signin"], json!({ "allowed": false }));
        assert_eq!(saved["net"]["network_prediction_options"], 2);
    }

    #[test]
    fn a_remote_host_never_gets_a_direct_route() {
        let options = parse(&["--user-data-dir=/p", "--runtime=/r", "--remote-debugging-port=9000", "--socks=4000"]).unwrap();
        let switches = switches(&options);
        let value = |name| switches.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str());
        assert_eq!(value("proxy-server"), Some("socks5://127.0.0.1:4000"));
        assert_eq!(value("proxy-bypass-list"), Some("<-loopback>"));
        assert_eq!(value("host-resolver-rules"), Some("MAP * ~NOTFOUND , EXCLUDE 127.0.0.1"));
        assert_eq!(value("disable-quic"), Some(""));
        assert!(!switches.iter().any(|(name, _)| name.contains("sandbox")));
    }
}
