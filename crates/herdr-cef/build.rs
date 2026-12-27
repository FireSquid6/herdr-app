fn main() {
    println!("cargo::rerun-if-env-changed=HERDR_CEF_RUNTIME");
    if let Ok(runtime) = std::env::var("HERDR_CEF_RUNTIME") {
        println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{runtime}");
        println!("cargo::rustc-env=HERDR_CEF_BUILT_WITH={runtime}");
    }
}
