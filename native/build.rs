//! Windows only: the executable's icon and version information.
//!
//! GPUI already embeds the application manifest (`gpui-pre`'s `windows-manifest` feature) and loads
//! icon id 1 for its windows, so this adds that icon and the version resource, and no manifest.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    windows_resources();
}

/// `winresource` is a build dependency on Windows hosts only, hence both checks.
#[cfg(windows)]
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/../src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed={icon}");
    // The two editions (src/edition.rs); the packaged executable of the shipping one is called `baton`.
    let (name, file) = match std::env::var_os("CARGO_FEATURE_SHIPPING") {
        Some(_) => ("Baton", "baton.exe"),
        None => ("Baton Preview", "baton-native.exe"),
    };
    // File and product version come from Cargo.toml.
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", name)
        .set("FileDescription", name)
        .set("CompanyName", "pmrazor")
        .set("OriginalFilename", file)
        .compile()
        .expect("embedding the Windows icon and version information failed");
}
