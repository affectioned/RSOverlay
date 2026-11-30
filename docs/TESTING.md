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

- **Block game input while pointing**: depends on SteamVR's own
  laser-mouse mode (`MakeOverlaysInteractiveIfVisible`), which only the
  real compositor implements.
- **Imported bindings in SteamVR**: that SteamVR lists the imported
  bindings as the current ones for RSOverlay after a restart (the files are
  validated against our action manifest, but only SteamVR reads them for real).
- **How things feel**: comfort of grab smoothing, text sharpness at a
  given resolution on a specific headset.
