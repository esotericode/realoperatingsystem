fn main() {
    println!("cargo:rerun-if-changed=kernel/link.ld");
    println!("cargo:rerun-if-env-changed=REALOS_VERSION");
    let mut version = std::env::var("REALOS_VERSION")
        .unwrap_or_else(|_| format!("{}-dev", env!("CARGO_PKG_VERSION")));
    if std::env::var_os("CARGO_FEATURE_FAULT_TESTS").is_some() {
        version.push_str("-test");
    }
    println!("cargo:rustc-env=REALOS_VERSION={version}");
}
