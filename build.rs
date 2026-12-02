//! Embeds the application icon and version info into the Windows executable.
//!
//! Needs a resource compiler (`rc.exe` from the Windows SDK, or `windres`). When none is found
//! the build goes on without the icon and says so in a warning: the program works the same, it
//! only shows the default icon. GitHub's Windows runners have the SDK, so release builds embed it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/undertow.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/undertow.ico")
        .set("ProductName", "Undertow")
        .set("FileDescription", "Undertow music player");
    if let Err(e) = res.compile() {
        println!(
            "cargo:warning=Windows icon not embedded ({e}); install the Windows SDK to get it"
        );
    }
}
