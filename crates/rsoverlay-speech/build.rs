// whisper.cpp's Vulkan backend links vulkan-1.dll. Load it lazily so a PC
// without a Vulkan loader still starts; voice typing then runs on the CPU
// (rsoverlay-speech/src/vulkan.rs answers the missing DLL).
fn main() {
    // `whisper_engine`: whisper.cpp is part of this build (Windows always,
    // Linux with the `whisper` feature).
    println!("cargo::rustc-check-cfg=cfg(whisper_engine)");
    // `whisper_vulkan`: ... and its Vulkan backend (Windows always, Linux
    // with the `vulkan` feature).
    println!("cargo::rustc-check-cfg=cfg(whisper_vulkan)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" || (os == "linux" && std::env::var_os("CARGO_FEATURE_WHISPER").is_some()) {
        println!("cargo:rustc-cfg=whisper_engine");
    }
    if os == "windows" || (os == "linux" && std::env::var_os("CARGO_FEATURE_VULKAN").is_some()) {
        println!("cargo:rustc-cfg=whisper_vulkan");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/DELAYLOAD:vulkan-1.dll");
        println!("cargo:rustc-link-arg=delayimp.lib");
    }
}
