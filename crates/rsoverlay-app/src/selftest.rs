//! `rsoverlay --linux-selftest [type TEXT]`: what the Linux backends see,
//! printed to stdout, usable over SSH without a headset.
//!
//! - audio: default sink / source, volumes, mute, the sinks / sources and
//!   the apps that are playing (`pactl`);
//! - Now playing: the MPRIS players on the D-Bus session bus;
//! - typing: whether /dev/uinput opens. With `type TEXT` it creates the
//!   virtual keyboard, waits a second for the compositor to notice it,
//!   types TEXT into whatever has focus and exits.

use anyhow::Result;

/// Run the self-test; `args` is what followed `--linux-selftest`.
pub fn run(args: &[String]) -> Result<()> {
    #[cfg(windows)]
    {
        let _ = args;
        println!("--linux-selftest checks the Linux backends and has nothing to do on Windows.");
        Ok(())
    }
    #[cfg(not(windows))]
    linux(args)
}

#[cfg(not(windows))]
fn linux(args: &[String]) -> Result<()> {
    use std::time::Duration;
    println!("== audio (pactl) ==");
    print!("{}", rsoverlay_audio::selftest_report());

    println!("
== now playing (MPRIS) ==");
    #[cfg(target_os = "linux")]
    print!("{}", rsoverlay_ui::mpris::report());
    #[cfg(not(target_os = "linux"))]
    println!("not available on this platform");

    println!("
== typing (uinput) ==");
    match rsoverlay_input::typing_unavailable() {
        None => println!("/dev/uinput opens: typing works"),
        Some(why) => println!("{why}"),
    }

    #[cfg(target_os = "linux")]
    {
        println!("
== desktop capture (portal + PipeWire) ==");
        print!("{}", rsoverlay_capture::report());
        println!("
== zero-copy capture (DMA-BUF into Vulkan) ==");
        print!("{}", crate::dmabuf_import::selftest_report());
        println!("
== microphone (parec) ==");
        let mics = rsoverlay_audio::mic::devices();
        if mics.is_empty() {
            println!("no microphones found (is pactl / parec installed?)");
        }
        for m in mics {
            println!("{} ({})", m.name, m.id);
        }
        println!("
== GPU load ==");
        let gpu = rsoverlay_sysinfo::gpu::Gpu::new();
        match gpu.read() {
            Some(r) => println!("busy {:?} %, video memory {:?} of {:?} bytes", r.busy_pct, r.vram_used, r.vram_total),
            None => println!("no AMD sysfs counters and no NVML: GPU load stays hidden"),
        }
    }

    if args.first().map(String::as_str) == Some("type") {
        let text = args[1..].join(" ");
        println!("
creating the virtual keyboard, typing {text:?} in 1 s ...");
        let injector = rsoverlay_input::InputInjector::new()?;
        std::thread::sleep(Duration::from_secs(1));
        let mut skipped = Vec::new();
        for c in text.chars() {
            if injector.type_char(c).is_err() {
                skipped.push(c);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        // Let the compositor read the last events before the device goes away.
        std::thread::sleep(Duration::from_millis(300));
        if skipped.is_empty() {
            println!("typed {} characters", text.chars().count());
        } else {
            println!("typed {} characters, skipped (not on a US layout, or no uinput): {skipped:?}", text.chars().count() - skipped.len());
        }
    } else if let Some(other) = args.first() {
        println!("
unknown self-test action {other:?}; try: --linux-selftest type \"hello\"");
    }
    Ok(())
}
