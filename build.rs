//! Build script: embeds the icon and version information into the Windows `.exe`.
//!
//! Cargo runs this before compiling the crate. It does nothing for other
//! targets (Linux uses `assets/icon.png` through the `.desktop` file instead).

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // `CARGO_CFG_TARGET_OS` is the OS being compiled *for*, which differs from
    // the build machine when cross-compiling.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/icon.ico")
        .set("ProductName", "Media Download Helper")
        .set("FileDescription", "Media Download Helper");
    // The file and product version come from `version` in Cargo.toml automatically.
    // A build script reports failure by panicking; the message ends up in cargo's output.
    resource
        .compile_for(env!("CARGO_PKG_NAME"))
        .expect("failed to embed the Windows icon and version information");
}
