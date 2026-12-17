fn main() {
    // Fluent is Slint's Windows 11 style; it also reads well on Linux desktops.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI failed to compile");

    // The app shares TailClip's version (repo root VERSION).
    let version = std::fs::read_to_string("../VERSION").unwrap_or_default();
    println!("cargo:rustc-env=TAILCLIP_VERSION={}", version.trim());
    println!("cargo:rerun-if-changed=../VERSION");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../assets/icon/TailClip.ico");
        res.set("ProductName", "TailClip");
        res.set("FileDescription", "TailClip");
        res.set("ProductVersion", version.trim());
        res.compile().expect("Windows resources failed to compile");
    }
}
