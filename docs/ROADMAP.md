# RSOverlay — Roadmap

Fed by two public wishlists — only user-facing feature requests were
extracted — plus a feature-level inventory of XSOverlay's user-facing options
(see [XSO_PARITY.md](XSO_PARITY.md)). No XSOverlay / OVR Toolkit code,
assets or strings are reused; every implementation is written from
scratch against public Windows / OpenVR APIs.

- **XSOverlay Issue Tracker** — https://github.com/Xiexe/XSOverlay-Issue-Tracker/issues
- **OVR Toolkit Steam Discussions** — https://steamcommunity.com/app/1068820/discussions

---

## What's shipped (M0 → M85)

Last reviewed 2026-11-26. Parity detail lives in
[XSO_PARITY.md](XSO_PARITY.md).

- **Foundations (M0–M17):** desktop preview, OpenVR overlay FFI, DXGI
  desktop mirror, egui dashboard, XSO-compatible notification WebSocket,
  VRChat OSC chatbox, SendInput click forwarding, VR preview, placement
  system, the real dashboard submitted to SteamVR via DX12.
- **Everyday features (M18–M38):** virtual keyboard + chords, persistent
  config with hot-reload, notification history, media controls,
  Reset defaults, curved overlays, Discord Rich Presence, 9 languages,
  now-playing → chatbox, battery widget, macros, per-window capture
  (WGC), volume mixer, dashboard redesign + motion, night light, system
  stats, battery → VRChat OSC, laser click / drag / scroll.
- **XSO-style VR shell (M44–M56):** wrist toolbar on the off hand,
  summoned dashboard, multiple window overlays, XSO grab model (push /
  pull / scale / two-hand), dock to world / head / hand, clip angle,
  UAC awareness + run as admin, pop-out widgets with merge / split, real
  key hold, SteamVR Input with XSO default bindings, global search,
  battery playtime, Performance card, 8 layout slots, look-based
  throttling, media theme, wrist customisation.
- **Own identity + polish (M57–M60):** RSOverlay's own design (AMOLED
  black, Inter, rose accent), labelled navigation everywhere, compact
  wrist with More, dock + close on every panel, launch with SteamVR, VR
  preview scenes and Steam store screenshots.
- **M61:** window edge docking (drop a window beside another → it snaps
  flush left / right / above / below and the two move together until
  Unlink); widgets dock too; resizing a docked panel pushes its
  neighbours so seams stay flush; layout slots remember docked groups.
  User-editable compact wrist (pick any actions + clock, batteries,
  media, layout slots, views) from Settings or in VR (More → Edit, tap
  to show / hide); batteries on the compact wrist by default. Wrist
  modules: session timer, CPU / GPU, RAM and Alerts status chips.
- **M62:** keyboard opacity; typing sounds (built-in synthesised clicks,
  volume, swappable WAV packs in `sounds/<pack>/`).
- **M63:** laser long-press → right click (opt-in) and double-click
  delay (a quick second click snaps onto the first).
- **M64:** per-window opacity — a slider on every window toolbar fades
  just the captured content (toolbar stays solid) so you can watch your
  game and still see the world; saved with layouts.
- **M65:** persistence audit — wrist pose / size and keyboard toggles
  (pinned, auto-repeat, compact / full, VRChat) survive restarts
  (`[vr_state]`); Restore last session (on by default) reopens the open
  windows at startup; config change detection is structural; pending
  saves flush on exit; round-trip test guards every setting.
- **M66:** hide the wrist toolbar (Settings › VR); low-battery chime.
- **M67:** window thumbnails in the Desktop picker (PrintWindow on a
  worker thread, every 2 s while the page is open; icon fallback).
- **M68:** notifications in VR (they were only drained by the desktop
  window): head-locked toast panel with size / height / distance;
  custom sounds for every alert (notification / warning / error / low
  battery: built-in, silent or any WAV in `sounds/`); client
  `audioPath` picks a category, never a file.
- **M69:** PC performance for VR players: busiest-core meter, SteamVR
  frame timing (game fps vs refresh, GPU headroom, reprojection), VR FPS
  and VRAM wrist chips; RSOverlay's own stats moved to Settings ›
  RSOverlay performance. Media polling moved off the UI thread.
- **M70 (first tester feedback):** the laser hits the panel drawn on top
  (explicit SteamVR sort layers; fixes the keyboard "ray angle");
  windows hide with the dashboard unless pinned; panels step aside for
  the SteamVR menu; one stick action at a time while grabbing; tilt with
  the controller; dedicated right / middle click actions; pointer size;
  panel resolution 1× / 1.5× / 2×.
- **M71:** releases: tag-driven GitHub builds (pre-releases for
  testers), opt-in update notice (never installs anything), `steam`
  build feature, SteamPipe beta upload job (off until the App ID exists),
  achievements draft ([ACHIEVEMENTS.md](ACHIEVEMENTS.md)).
- **M72:** sideways scrolling (stick X, tilt-wheel on captured windows);
  hide battery devices; mute notifications per app.
- **M73:** Focus mode on the wrist: notifications wait in history, the
  windows you aren't working in dim.
- **M74:** resize the real window from its VR toolbar (Size menu).
- **M75:** All monitors (every monitor on an arc around you, left to
  right as on the desk, pinned) and Big screen (main monitor, 2.2 m and
  curved, pinned; curvature saved with layouts).
- **M76 (parity sweep):** vibration strength, grab smoothing, clock
  (12 h / 24 h) and date format, keyboard language quick-switch;
  XSO_PARITY.md re-reviewed. Release notes are hand-written per tag
  (`docs/releases/`).
- **M77 (parity, continued):** no console window (log file + crash
  dialog, Report a problem / Open logs); mouse follows the laser
  (optional); gamepad shortcuts; wrist background image; touch input for
  windows; block game input while pointing (experimental); refresh rate
  for panels you aren't looking at.
- **M78:** in-app updates (Install update: download with progress,
  SHA-256 check, swap, restart) and what's new before / after updating;
  Focus follow-ups (dimmed windows throttled, auto-off when the last
  window closes); auto-hide window toolbars; per-window "Keep smooth
  when not looking"; hide apps from the window picker; language picker
  hidden until the UI is translated.
- **M79:** system-wide mic mute and push-to-talk: a wrist Mic button and a
  bindable SteamVR action mute the Windows microphone itself (Default and
  Communications devices), in Toggle, Hold to talk or Hold to mute modes;
  state follows Windows / headset-button mutes and default-device changes;
  soft chime + haptic tick; voice typing opens a muted mic and re-mutes it;
  the hold modes restore the mic on exit and after a crash.
- **M80:** audio device switching in VR: output and microphone pickers on
  the Volume card (Audio page, Volume widget) that set the Windows default
  (all three roles) through `IPolicyConfig`.
- **M81:** session stats on the wrist: cable turns (signed, from the
  headset's yaw in SteamVR's raw tracking space, so recenters and
  RSPlayspace / SpaceSync moves don't count; survives tracking gaps,
  ignores jumps; hidden on wireless headsets), distance walked (jitter
  and teleports filtered), and dropped / reprojected frames from
  `IVRCompositor::GetCumulativeStats`. Three new status chips (off by
  default), rows on the PC performance card, hold a chip or press Reset to
  start over.
- **M82:** keyboard favourites: up to five saved set-ups (pose, width,
  layout, opacity, pin, repeat, VRChat mode) saved and switched from a star
  on the keyboard's bar; the keyboard glides to the saved spot, never while
  grabbed. Rename / delete in Settings › Keyboard. Stored in `config.toml`.
- **M83:** per-app notification sounds: each app that has sent notifications
  (the per-app mute list) can be Default (the type-based sound), Silent
  (toast, no sound), Built-in or any WAV in `sounds/`, in Settings ›
  Notifications. Mute is unchanged (no toast, no sound). A per-app choice
  replaces the category's sound; an app asking for `"none"` stays silent;
  an app can still never name a file. Stored as `[notifications.app_sounds]`;
  old configs are Default everywhere.
- **M84:** Discord mute shortcut on the mic button: Settings › Microphone ›
  Also press Discord's mute key (off by default) plus the combination set in
  Discord. Pressed once per mute change the user makes (Toggle: each toggle;
  hold modes: on press and release; wrist click: once), never for Windows /
  headset-side changes, voice typing, device changes or the start / exit
  restores. Discord's state can't be read, so a hand-clicked Discord mute
  puts the two out of step until the next change.
- **M85:** first-run tutorial: a small floating card in VR (six steps, Back /
  Next, "Skip tutorial" always there, "n of 6") for a brand-new install only.
  "Brand new" = no `config.toml` at start (`Config::load_first_run` sets
  `[tutorial] pending = true`); existing configs lack the field and never see
  it, and an XSOverlay import clears it. Finishing or skipping clears
  `pending`; quitting half way shows it again next start. Settings › Help ›
  Show the tutorial again starts it. Steps move on by themselves when the
  thing happens (laser on the wrist, a window added, a panel grabbed, the
  keyboard opened); Next always works. Button names (grip, thumbstick /
  trackpad, the dashboard double-press) come from SteamVR's controller type
  matching the shipped binding files; other types (Steam Frame) get generic
  words. The card is its own overlay that exists only while the tutorial
  runs, takes the laser when it is the nearest panel, and comes back in
  front of you if you turn away. Preview: `--vr-preview --scene tutorial-1`
  to `tutorial-6`.

## XSOverlay parity: remaining gaps

Ranked by value ÷ cost; full table in [XSO_PARITY.md](XSO_PARITY.md).

See [XSO_PARITY.md](XSO_PARITY.md) › Remaining gaps.

## Linux (next up)

Moved ahead of translating the UI by the owner on 2026-12-01. Desktop
Linux (x86_64) with SteamVR first, for all four rsvr-apps; native Steam
Frame builds come after. Done app by app, smallest first, so the shared
SteamVR-on-Linux plumbing is proven on the easy one:

1. **RSPlayspace.** Its logic (rsp-core) is already platform-free. Needs:
   the dashboard texture handed to SteamVR as Vulkan instead of D3D12, a
   portable updater (HTTPS + SHA-256 instead of WinHTTP / CNG), SteamVR
   registration paths, a lock file instead of the Windows mutex.
2. **RSFaceTracking.** rsf-core is platform-free and the network sources
   (Babble, ALVR, PICO, Steam Link, phone apps, VMC, BrokenEye, ETVR)
   carry over. Windows-only vendor DLL sources (SRanipal, Vive Streaming,
   Varjo) and Virtual Desktop's shared memory stay Windows-only. Same
   Vulkan / updater work as RSPlayspace.
3. **RSVR Setup.** Installs to ~/.local/share/rsvr-apps, .desktop
   entries instead of Start menu shortcuts and the Apps list, Steam's
   config under ~/.steam/steam/config.
4. **RSOverlay** (largest). *Phase 1 is in (builds for x86-64 and arm64,
   runs in VR on the Steam Frame):* the whole UI, layouts, notifications,
   VRChat OSC, Discord, the updater, SteamVR bindings; the dashboard and
   wrist textures go to SteamVR as Vulkan images (`gpu_vulkan.rs`). The
   Windows-only parts were stubbed first and say so. *Phase 2* (audio and
   mic through pactl, MPRIS, the uinput keyboard, /proc stats) and *phase 3*
   are in: desktop / window capture through the XDG desktop portal's
   ScreenCast + PipeWire (shared-memory frames, one CPU copy per frame;
   restore tokens keep screens), the mouse through the portal's
   RemoteDesktop (uinput absolute pointer as fallback), desktop
   notifications as toasts (opt-in), voice typing (parec + whisper.cpp on
   the CPU), GPU load from amdgpu sysfs / NVML. *Phase 4 (code in, needs
   a Linux GPU to prove):* zero-copy capture (the stream is offered
   DMA-BUFs with the modifiers the GPU can sample, each frame is imported
   into Vulkan and drawn into the panel on the GPU; shared memory stays
   the automatic fall-back, `--linux-selftest` and the log say which is in
   use) and whisper.cpp's Vulkan backend on Linux (`whisper-vulkan`
   feature; GPU voice typing like Windows, CPU fall-back; in the x64
   release, arm64 ships the CPU build until its CI has built the Vulkan
   one). Still to do: Intel GPU load, window move / resize from VR, X11
   XComposite capture for sessions without a portal, DMA-BUF explicit sync
   and multi-plane (compressed) modifiers. *OVR #1, the single
   loudest OVRT ask.*

Testing: CI builds and runs the unit tests on Linux for every change;
SteamVR itself needs a Linux PC (the owner's or a tester's) for each app
before its first Linux beta. Packaging: a tarball with the binary first;
AppImage / Flatpak later if testers ask.

## Working in VR (productivity track)

RSOverlay should be a daily driver for people who *work* in VR, not
only play. Foundations already shipped: window overlays with a real
mouse (press / drag / right-click / wheel), 8 layout slots, a
physical-style keyboard that types in any language, global search,
macros, DPI-correct input, dock-anywhere panels. The VR preview's
"work" scene (`--vr-preview --scene work`) shows the target setup.

1. **Translate the UI** — route every string through the i18n tables,
   then translations checked by native speakers (the language picker is
   hidden until then).
   - **Automatic language:** on first start, use the language Windows
     itself is displayed in (the Windows display / UI language), not the
     user's region or location. Falls back to English when that language
     isn't translated yet. Choosing a language in Settings overrides it
     and is kept.

## Replacing OpenVR Advanced Settings

Planned 2026-11-28 with testers. OVRAS's playspace features (drag and
turn, offsets, recenter handling, fix floor, auto-turn) live in the
separate app **RSPlayspace**. The rest worth keeping comes into
RSOverlay, in this order:

1. **Mic mute and push-to-talk, system-wide. Shipped (M79).** A wrist button and a
   SteamVR binding to mute the Windows mic itself (WASAPI), so Discord,
   VRChat and everything else are muted at once. Modes: toggle, hold to
   talk, hold to mute. A mute icon on the wrist and a short sound on mute
   and unmute. Reuses the mic code from voice typing.
   - **Discord mute shortcut. Shipped (M84).** For people who want Discord's own
     mute (the red icon), the button also presses the mute key set in Discord
     (Settings › Microphone). Ties in with the Discord button bar below.
2. **Audio device switching in VR. Shipped (M80).** Pick the output (headset, speakers)
   and the mic from the volume panel, without taking the headset off.
3. **Session stats on the wrist. Shipped (M81).** Cable turn counter (how far
   you've physically turned; the counter comes from RSPlayspace and
   survives recenters and tracking gaps), distance walked, dropped and
   reprojected frames.
4. **Chaperone helpers** (least certain; SteamVR covers some of this):
   saved chaperone profiles, show the bounds when you get close, a
   proximity warning.

Left out on purpose: video and colour tweaks, motion smoothing toggles
and SteamVR settings mirrors (SteamVR's own settings do these), and
OVRAS's keyboard tools (RSOverlay's keyboard already covers them).

## Mid-term

- **Notifications polish.** History (also as a pop-out widget),
  clear-all, VR size / offset, per-app mute and per-app sounds (M83)
  shipped. *XSO #127/#128/#131.*
- **Per-layout keyboard presets. Favourites shipped (M82).** Layout slots
  already store the keyboard pose (M53); the keyboard now also has up to
  five favourites with a quick-switch star. Not done: a favourite that
  follows a layout slot, and favourites relative to the head instead of
  the world. *XSO #185/#316/#337; OVR #6.*
- **Service discovery via mDNS** so companion apps autoconnect to the
  notification server (XSO #188).
- **Discord button bar** (mute / deafen) next to the media controls
  (XSO #119/#120).
- **Hand-tracking input** (OVR #5): fingertip typing via OpenXR
  skeletal tracking.

## Long-term

- **OpenXR path alongside OpenVR.** Opens the door for the flight-sim
  crowd on non-SteamVR runtimes. *OVR #2.*
- **Running natively on the Steam Frame** (its own Linux, arm64, with the
  PC's desktop streamed to it; XSOverlay shipped a preliminary version in
  its 2026-11-30 .NET rewrite beta). After the desktop Linux builds below.
  Bonus: apps streamed from the PC show a "?" icon in the Frame's
  dashboard; apps running on the headset don't (Babble's Frame runtime has
  its icon), so native builds fix that too. The Frame is also our only
  real Linux SteamVR to test on (SSH; see the Linux section).
- **End-user customization beyond accent.** Density presets, layout
  grid override, per-panel opacity, saved "profiles" users can swap at
  runtime. VR text size already ships (Accessibility); groundwork is in
  `theme.rs` tokens + the Appearance card.
- **`wry` WebView2 opt-in browser overlay.** Explicitly opt-in — not the
  always-on Chromium dependency XSO/OVRT ship.

## Explicit non-goals

- **Clipboard history / clipboard capture.** Reading or storing what
  users copy (passwords, tokens, private messages) breaks the project's
  privacy & security rule. The keyboard's Copy / Paste buttons only send
  the normal Ctrl+C / Ctrl+V keystrokes; RSOverlay never reads or keeps
  clipboard contents.

- **Chromium baked in by default.** Chromium is the architectural choice
  that makes XSOverlay cost 1 GB RAM. `wry` is opt-in only.
- **Unity workshop asset pipeline** (OVR has one). Not reimplementing.
- **Cloud STT dependencies** for voice-to-chatbox (OVR's Google-Cloud
  path). Local-only speech, or not at all, when we get there.
- **Dylib plugins.** Ever. WASM + `wasmtime` is the plugin surface.
- **Telemetry on by default.** Opt-in only.
