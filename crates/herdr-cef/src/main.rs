#[cfg(target_os = "linux")]
mod accessibility;
#[cfg(target_os = "linux")]
mod arguments;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod devtools;
#[cfg(target_os = "linux")]
mod engine;
#[cfg(target_os = "linux")]
mod handlers;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod page;
#[cfg(target_os = "linux")]
mod surfaces;

#[cfg(target_os = "linux")]
fn main() {
    if std::env::args_os().nth(1).is_some_and(|asked| asked == "--notices") {
        print!("{}", include_str!("../THIRD-PARTY-NOTICES"));
        if let Some(runtime) = option_env!("HERDR_CEF_BUILT_WITH") {
            println!("CEF and Chromium: {runtime}/notices/LICENSE.txt and {runtime}/notices/CREDITS.html");
        }
        return;
    }
    std::process::exit(engine::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("herdr-cef: this platform has not been validated");
    std::process::exit(2);
}
