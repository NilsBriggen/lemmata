fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    // The target triple, which an opt-in crash report names so the relay can pick this build's
    // debug symbols (crash.rs).
    println!(
        "cargo:rustc-env=LEMMATA_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
    // Windows gives the main thread 1 MiB of stack, Linux and macOS 8 MiB. The interface, the
    // maths layout and the parsers recurse on that thread, so deep input that is fine elsewhere
    // overflows it on Windows (an abort no panic hook sees). Reserve the 8 MiB the others have.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg-bins=/STACK:8388608"),
            Ok("gnu") => println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608"),
            _ => {}
        }
    }
    // The .exe's own icon, which Explorer, shortcuts and the taskbar show (needs the Windows SDK's
    // rc.exe, which the MSVC toolchain brings).
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icons/icon.ico");
        res.compile().expect("embedding the app icon");
    }
}
