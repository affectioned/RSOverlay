//! "Also press Discord's mute key": when the Mic button or the SteamVR
//! binding changes the mute, the combination the user set in Discord
//! (User Settings > Keybinds > Toggle Mute) is pressed as well, so Discord
//! shows its own red mute.
//!
//! Discord's key *toggles*, and there is no way to read Discord's state.
//! So the rule is one press per mute change that the user caused
//! ([`Cause::Input`]): a toggle in Toggle mode, and both the press and the
//! release of the binding in the hold modes (Discord follows the
//! mic). Changes that came from elsewhere never press anything: Windows or a
//! headset button muting the mic, a new default device, voice typing
//! opening the mic, the start-up look at the mic, and the restores on
//! exit or after a crash (those produce no event at all).

use rsoverlay_audio::micmute::{Cause, MicEvent};
use rsoverlay_core::config::MicCfg;
use rsoverlay_input::{InputInjector, Shortcut};

/// Something that can press a key combination (a fake in tests).
pub trait KeySender {
    fn send(&self, keys: &Shortcut) -> anyhow::Result<()>;
}

impl KeySender for InputInjector {
    fn send(&self, keys: &Shortcut) -> anyhow::Result<()> {
        self.send_shortcut(keys)
    }
}

/// The combination to press, when the option is on and the text parses.
pub fn configured_keys(cfg: &MicCfg) -> Option<Shortcut> {
    if !cfg.discord_mute {
        return None;
    }
    cfg.discord_keys.trim().to_ascii_lowercase().parse::<Shortcut>().ok()
}

/// How many presses these changes call for.
pub fn presses(events: &[MicEvent]) -> usize {
    events.iter().filter(|e| e.cause == Cause::Input).count()
}

/// Press Discord's key for the changes in `events`. Returns how many
/// presses were made.
pub fn forward(events: &[MicEvent], cfg: &MicCfg, sender: Option<&dyn KeySender>) -> usize {
    let (Some(keys), Some(sender)) = (configured_keys(cfg), sender) else { return 0 };
    let mut sent = 0;
    for _ in 0..presses(events) {
        match sender.send(&keys) {
            Ok(()) => sent += 1,
            Err(e) => {
                tracing::warn!("Discord mute key not sent: {e:#}");
                break;
            }
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        sent: RefCell<Vec<Shortcut>>,
        fail: bool,
    }

    impl KeySender for Fake {
        fn send(&self, keys: &Shortcut) -> anyhow::Result<()> {
            if self.fail {
                anyhow::bail!("blocked");
            }
            self.sent.borrow_mut().push(*keys);
            Ok(())
        }
    }

    fn cfg(on: bool, keys: &str) -> MicCfg {
        MicCfg { discord_mute: on, discord_keys: keys.into(), ..Default::default() }
    }

    fn ev(muted: bool, cause: Cause) -> MicEvent {
        MicEvent { muted, cause }
    }

    #[test]
    fn off_by_default_and_without_keys_nothing_is_sent() {
        let f = Fake::default();
        let e = [ev(true, Cause::Input)];
        assert_eq!(forward(&e, &MicCfg::default(), Some(&f)), 0);
        assert_eq!(forward(&e, &cfg(false, "ctrl+shift+f13"), Some(&f)), 0);
        assert_eq!(forward(&e, &cfg(true, ""), Some(&f)), 0);
        assert_eq!(forward(&e, &cfg(true, "ctrl+"), Some(&f)), 0);
        assert!(f.sent.borrow().is_empty());
    }

    #[test]
    fn each_user_change_presses_once_with_the_parsed_combo() {
        let f = Fake::default();
        // Toggle: mute, unmute. Hold to talk: press (unmute), release (mute).
        let e = [ev(true, Cause::Input), ev(false, Cause::Input)];
        assert_eq!(forward(&e, &cfg(true, " Ctrl+Shift+F13 "), Some(&f)), 2);
        let want: Shortcut = "ctrl+shift+f13".parse().unwrap();
        assert_eq!(*f.sent.borrow(), vec![want, want]);
    }

    #[test]
    fn changes_from_elsewhere_never_press() {
        let f = Fake::default();
        let e = [ev(true, Cause::External), ev(false, Cause::Voice), ev(true, Cause::External)];
        assert_eq!(forward(&e, &cfg(true, "f13"), Some(&f)), 0);
        // A mix: only the user's own change counts.
        let e = [ev(true, Cause::External), ev(false, Cause::Input)];
        assert_eq!(forward(&e, &cfg(true, "f13"), Some(&f)), 1);
    }

    #[test]
    fn no_injector_or_a_failing_one_does_not_panic_or_retry() {
        let e = [ev(true, Cause::Input), ev(false, Cause::Input)];
        assert_eq!(forward(&e, &cfg(true, "f13"), None), 0);
        let f = Fake { fail: true, ..Default::default() };
        assert_eq!(forward(&e, &cfg(true, "f13"), Some(&f)), 0);
    }
}
