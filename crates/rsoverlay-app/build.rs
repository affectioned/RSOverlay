// whisper.cpp's Vulkan backend links vulkan-1.dll. Load it lazily so a PC
// without a Vulkan loader still starts; voice typing then runs on the CPU
// (rsoverlay-speech/src/vulkan.rs answers the missing DLL).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/DELAYLOAD:vulkan-1.dll");
        println!("cargo:rustc-link-arg=delayimp.lib");
    }
}
