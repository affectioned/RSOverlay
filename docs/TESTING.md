# Testing without a headset

RSOverlay is built so changes can be verified automatically, by a person
or an AI agent, without putting on a headset. Headset testing is for what
genuinely needs SteamVR (listed at the end).

```sh
cargo test --workspace                 # everything below that runs anywhere
cargo test --workspace -- --ignored    # + live / desktop tests (see each)
cargo clippy --workspace --all-targets -- -D warnings
```

## Harnesses

| What | Where | How it works |
|---|---|---|
| **VR interaction** | `crates/rsoverlay-app/src/vr_logic.rs` (`sim` tests) | The VR loop's decisions (laser picking with layers, grab pose with / without tilt, stick lock, what shows or hides, render throttling, toolbar auto-hide, focus) live in pure functions the loop calls. Tests drive them with scripted controller sessions against `SimOverlay`, a stand-in for SteamVR's overlay ray hits. |
| **UI with laser input** | `crates/rsoverlay-ui/src/views.rs` (`laser_integration_tests`, `search_integration_tests`, `gamepad_capture_tests`) | Real egui frames fed with scripted laser samples / pad states; assert on clicks, pages, highlights, saved settings. |
| **Updater** | `crates/rsoverlay-core/src/update.rs` (`sandbox`), `crates/rsoverlay-ui/src/updates.rs` | Fake release server (transport), throwaway exe in a temp folder: verified download with progress, tampered / wrong files, off-site URLs, locked-exe rollback, restart waiting for the old process, and the UI's install states. `updates::auto_install`: a found release is downloaded, verified and swapped in with no click; automatic installs off only offers it; a failed checksum installs nothing and is retried at the next check. The card test clicks **Restart now** in a real egui frame. |
| **Update settings migration** | `rsoverlay-core` `config::updates_rev_tests`, `rsoverlay-app` `preview::…::old_update_settings_are_migrated_once_and_saved` | Old configs (test builds off, no `rev`) get checking, automatic installs and the build's channel once; `rev` is saved and later choices stick; test builds default by channel. |
| **Updater, live** | `update::live` (ignored) | Real GitHub API and a real release-asset download through the CDN redirect. |
| **Import from XSOverlay** | `crates/rsoverlay-core/src/xso_import.rs` (tests), `rsoverlay-ui` `xso_import::tests`, `rsoverlay-app` `preview::config_roundtrip_tests` | Synthesised XSOverlay files in a temp "Steam" (settings JSON, `steamvr.vrsettings` with workshop and `file:///` choices, binding JSON): expected RSOverlay config, translated bindings (valid against RSOverlay's `actions.json`), backup, install into the manifest, unknown / mistyped fields ignored, nothing found = nothing offered, XSOverlay's files untouched. The card is driven by real egui clicks (Import / Not now / Import again / Use RSOverlay's own bindings); an import applied to the running UI comes back out as the saved config. `real_machine` (ignored) reads this PC's real files, read-only, and prints what an import would do. Render the card: `RSO_XSO_DEMO=found\|done --settings-cards DIR`. SteamVR picking the files up needs a SteamVR restart: only a headset session shows it in its binding screen. |
| **Mic mute / push-to-talk** | `crates/rsoverlay-audio/src/micmute.rs` (`tests`, `live_mute_round_trip_restores_the_mic` ignored), `rsoverlay-audio` `cues`, `rsoverlay-ui` `views::mic_tests`, `rsoverlay-app` `preview::…::mic_button_is_added_once_to_the_full_toolbar` | The state machine (Toggle / Hold to talk / Hold to mute, wrist latch, outside changes adopted, a write still in flight not mistaken for one, voice typing opening and re-muting, a new default mic inheriting the mute, exit restore, crash marker) runs against a fake system and a fake marker file. The live test mutes the real default mic for about 0.35 s through the real WASAPI worker and restores it (guard + marker removal asserted). The binding, haptic tick and a real headset button need a headset session. |
| **Per-app notification sounds** | `rsoverlay-ui` `views::mute_tests` (`per_app_sound_…`, `the_per_app_list_…`), `rsoverlay-app` `preview::…::per_app_sounds_default_to_none_and_round_trip` | The decision (unlisted app = category slot; listed = its sound whatever the category; Silent = toast without sound; sender `"none"` stays silent; mute = nothing), the app list (history + muted + saved), and the config round trip with an old config having none. Hearing the chosen file / the picker with a real list needs a person. |
| **Discord mute key** | `crates/rsoverlay-app/src/discord_mute.rs` (`tests`), `preview::…::mic_button_is_added_once_to_the_full_toolbar` (config round trip) | A fake key sender: nothing when off / no or bad combo / no injector; one press per user-caused mute change (toggle, hold press and release, click); none for Windows-side, voice-typing or device changes; a failing sender stops without a panic. Real keypresses are never sent in tests. A real Discord reacting to the key, and a headset session, need a person. |
| **Audio device switching** | `crates/rsoverlay-audio/src/policy.rs` (layout test), `devices.rs` (`tests`, `live_*` ignored) | The `IPolicyConfig` vtable layout is pinned by offsets; the live tests (read-only) check the interface exists, that slot 3 (GetMixFormat) returns the same format as the public `IAudioClient`, and that SetDefaultEndpoint with a bogus id fails with `ERROR_NOT_FOUND` and moves no default. Actually switching a default is never done in tests. Render the pickers: `--vr-preview --scene audio-outputs`; the muted wrist: `--scene wrist-muted`. |
| **Session stats** | `crates/rsoverlay-core/src/session.rs` (`tests`), `rsoverlay-ui` `wrist::tests::session_chips_…`, `rsoverlay-openvr` `sys.rs` offset asserts | The cable-turn counter (signed turns across the wrap, tracking gaps under half a turn, 120 degree jumps ignored, looking straight up), the distance integrator (5 mm jitter ignored, steps summed, 3 m teleports ignored, gaps), frame-counter deltas (baseline at the first reading, a new game's frames counted, resets, counters going backwards), wireless detection and the chip texts / red thresholds run on fake poses and counters. `IVRCompositor_029` slot 13 (`GetCumulativeStats`) and the 112-byte struct are pinned by compile-time asserts against the master `openvr_capi.h`. Render: `--vr-preview --scene wrist-session` (made-up numbers). Real tracking and SteamVR's real counters need a headset. |
| **Keyboard favourites** | `crates/rsoverlay-core/src/kbfav.rs` (`tests`), `rsoverlay-app` `vr_logic::glide_tests`, `preview::…::keyboard_favourites_survive_a_restart_and_old_configs_have_none` | Save with auto names, delete, the cap of five, rename rules, cycling, TOML round trip, a hand-edited file repaired on load (too many, NaN poses, bad widths, duplicate names), old configs with none, the glide's start / midpoint / end. Render the list: `--vr-preview --scene keyboard-favs`. Pointing at the star and the list with a real laser, and the glide itself, need a headset. |
| **First-run tutorial** | `rsoverlay-core` `config::tests::tutorial_is_for_fresh_installs_only`, `rsoverlay-ui` `tutorial::tests`, `rsoverlay-app` `preview::…::tutorial_*`, `vr_logic::sim::tutorial_*` | Who sees it: no config file = pending, an old config or a corrupt one = not, finishing / skipping is saved and stays gone, quitting half way offers it again, "Show again" is saved, an XSOverlay import's starting config has it off. The steps: Back / Next / Skip through real egui clicks on the card, the last Next ends it, each auto-advance (wrist pointed at, window added, grab, keyboard open) only after the thing was not already true on arrival, one signal moves one step, step 1 never moves alone. Controller names per type (Index, Touch, Vive, WMR, other) and the wrist side. The card's placement (ahead, to the right, facing you) and sight cone. Render the steps: `--vr-preview --scene tutorial-1` to `tutorial-6`; the Settings row is the `help` card of `--settings-cards`. Seeing it in a headset, the laser clicking its buttons, and SteamVR's real controller type strings need a person. |
| **DJ layout and window crop** | `rsoverlay-core` `crop::tests`, `dj::tests`, `layouts::tests` (crop round trip), `rsoverlay-ui` `window_panel::crop_tests`, `search::dj_tests`, `rsoverlay-app` `vr_logic::crop_tests` | Crop math (panel point to window pixel, never past the last pixel, aspect from the cropped pixels, uv inside the oversized capture texture, minimum size, bad saved values), real egui frames (a drag in crop mode draws the rectangle; a cropped panel's drawn rect keeps the crop's proportions), panel width keeping metres per pixel through crop / edit / done, the DJ matching (program first, title only when the program is unknown; rekordbox, Serato DJ Pro / Lite, any case; main + second window), the desk pose (ahead, below the eyes, tilted, second window to the right), and the layout file round trip. Render: `--vr-preview --scene crop` and `--scene crop-edit`. Placing real rekordbox / Serato windows, dragging with a real laser and the window size in the headset need a headset session. |
| **Gamepad** | `crates/rsoverlay-input/src/gamepad.rs` | Scripted fake pads: combining, 2 s rescans, hot-plug, one-shot chords. |
| **Touch input** | `crates/rsoverlay-input/src/touch.rs` (`harness`, ignored) | Injects real touches into a small topmost test window of our own and checks the pointer messages it receives. Only injects after confirming that window is under the point, so nothing else on the desktop is touched. Needs an interactive desktop. |
| **Window program names** | `crates/rsoverlay-capture/src/window.rs` (ignored) | Lists the real open windows with their program. |
| **Desktop stream quality** | `crates/rsoverlay-render/src/mips.rs` | On the real GPU: 1-texel stripes (small text) must average to grey one mip down, i.e. a big desktop drawn into a smaller panel is filtered, not point-sampled. Skips without a GPU adapter. |
| **Images** | `--settings-cards DIR`, `--vr-preview --scene <preset> --screenshot <png> --exit-after N` | Headless renders of every Settings card and of the VR scenes (see `docs/store/README.md`). Look at them to check layout. |
| **Version stamping** | `RSO_VERSION=… RSO_NOTES="$(cat docs/releases/<tag>.md)" cargo run -- --settings-cards …` | Renders the Updates card as a release build would show it. Add `RSO_UPDATE_DEMO=available\|downloading\|installed\|failed` to render that update state (never goes online). |

## Rules for new work

- Every feature or fix comes with a way to verify it here: a unit /
  scripted-session test, a fake for the OS or network part, or a render
  to look at. Build the harness as part of the change.
- Never test with side effects on the real desktop or SteamVR (injecting
  into other apps, launching SteamVR); use a sandbox like the ones above.
- Only call something "needs headset testing" when no harness can reach
  it, and say why.

## Voice typing on the GPU

- `cargo run -p rsoverlay-speech --example bench -- <16 kHz mono wav> gpu|cpu [runs]`
  logs model load, warm-up (the first GPU run compiles shaders: ~15 s on a
  cold driver cache, ~0.15 s after), per-run time, video memory and the
  text. No OpenVR involved. Make a clip with System.Speech
  (`SetOutputToWaveFile` with a 16 kHz mono 16-bit format).
- `GGML_VK_VISIBLE_DEVICES=99` (no usable GPU) must give "CPU (no usable
  GPU)"; copying the exe and patching every `vulkan-1.dll` string in it to
  `vulkan-9.dll` simulates a PC without Vulkan ("CPU (no Vulkan driver
  found)", no crash).
- The GPU/CPU decision is `rsoverlay_speech::choose` (unit tested); the
  Settings › Keyboard card shows the device in use.

## Still needs a headset

- **First-run tutorial**: that the card shows in front of you on a fresh
  install, that the laser clicks Back / Next / Skip and the click never
  reaches a panel behind it, that each step moves on by itself (wrist,
  Add, grip, keyboard), the button names for your controller (SteamVR's
  type strings are only read from real hardware; Steam Frame and other
  unknown types show "stick" and "grip"), and that the card is readable and
  not in the way at 0.8 m.
- **Session stats**: that SteamVR's raw tracking space really ignores
  RSPlayspace and recenters on your headset, that cable turns read right
  after a long spin, that the wireless detection matches your headset, and
  that `GetCumulativeStats` returns your game's counters.
- **Keyboard favourites**: tapping the star and the list with the laser,
  and how the glide feels.

- **Block game input while pointing**: depends on SteamVR's own
  laser-mouse mode (`MakeOverlaysInteractiveIfVisible`), which only the
  real compositor implements.
- **Imported bindings in SteamVR**: that SteamVR lists the imported
  bindings as the current ones for RSOverlay after a restart (the files are
  validated against our action manifest, but only SteamVR reads them for real).
- **How things feel**: comfort of grab smoothing, text sharpness at a
  given resolution on a specific headset.
