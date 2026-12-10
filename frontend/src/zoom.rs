//! Desktop app zoom: the allowed levels and the fixed Ctrl/⌘ + `=`/`-`/`0`
//! shortcuts. Browsers keep their own zoom; the web client never intercepts it.
use crate::keyboard::{AppShortcuts, Keys};

/// Zoom levels in percent, like browsers offer.
pub const LEVELS: [u16; 11] = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
pub const DEFAULT: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    In,
    Out,
    Reset,
}

/// The zoom step for a key press: Ctrl or ⌘ (not both, no Alt, so AltGr
/// characters are not taken) with `=`/`+`, `-` or `0`, matched by the typed
/// character so every layout works (Turkish Q types `=` with Shift+0), plus
/// the numeric keypad.
pub fn step(keys: &Keys) -> Option<Step> {
    if keys.control == keys.meta || keys.alt {
        return None;
    }
    match (keys.key, keys.code) {
        (_, "NumpadAdd") | ("=" | "+", _) => Some(Step::In),
        (_, "NumpadSubtract") | ("-", _) => Some(Step::Out),
        // Keypad 0 types "0" only with Num Lock on; otherwise it is Insert
        // (Ctrl+Insert copies).
        ("0", _) => Some(Step::Reset),
        _ => None,
    }
}

/// A zoom key gives way to an app command only when the user recorded that
/// command's shortcut. Default chords match physical keys, and on German or
/// Nordic layouts `-` sits on the `Slash` key of the default Ctrl+/ help.
pub fn yields(shortcuts: &AppShortcuts, keys: &Keys, typing: bool) -> bool {
    let defaults = AppShortcuts::default();
    shortcuts
        .command(keys, typing)
        .is_some_and(|command| shortcuts.get(command) != defaults.get(command))
}

/// The nearest allowed level; damaged values fall back to 100%.
pub fn snap(level: u16) -> u16 {
    LEVELS
        .iter()
        .copied()
        .min_by_key(|l| l.abs_diff(level))
        .filter(|_| (LEVELS[0]..=LEVELS[LEVELS.len() - 1]).contains(&level))
        .unwrap_or(DEFAULT)
}

/// The level after `step`, staying within 50%–200%.
pub fn apply(level: u16, step: Step) -> u16 {
    let level = snap(level);
    match step {
        Step::Reset => DEFAULT,
        Step::In => LEVELS.iter().copied().find(|l| *l > level).unwrap_or(level),
        Step::Out => LEVELS
            .iter()
            .rev()
            .copied()
            .find(|l| *l < level)
            .unwrap_or(level),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys<'a>(key: &'a str, code: &'a str, control: bool, meta: bool) -> Keys<'a> {
        Keys {
            key,
            code,
            control,
            meta,
            ..Keys::default()
        }
    }

    #[test]
    fn primary_modifier_with_plus_minus_zero_zooms_on_any_layout() {
        assert_eq!(step(&keys("=", "Equal", true, false)), Some(Step::In));
        assert_eq!(step(&keys("+", "Equal", true, false)), Some(Step::In));
        assert_eq!(step(&keys("=", "Equal", false, true)), Some(Step::In));
        assert_eq!(step(&keys("-", "Minus", true, false)), Some(Step::Out));
        assert_eq!(step(&keys("0", "Digit0", true, false)), Some(Step::Reset));
        // Turkish Q: Shift+0 types "=", "-" sits on the Equal key.
        let mut turkish = keys("=", "Digit0", true, false);
        turkish.shift = true;
        assert_eq!(step(&turkish), Some(Step::In));
        assert_eq!(step(&keys("-", "Equal", true, false)), Some(Step::Out));
        // Numeric keypad, also without Num Lock.
        assert_eq!(step(&keys("+", "NumpadAdd", true, false)), Some(Step::In));
        assert_eq!(step(&keys("0", "Numpad0", true, false)), Some(Step::Reset));
        // Without Num Lock, Ctrl+Insert stays Copy.
        assert_eq!(step(&keys("Insert", "Numpad0", true, false)), None);
    }

    #[test]
    fn other_chords_are_left_alone() {
        assert_eq!(step(&keys("=", "Equal", false, false)), None);
        assert_eq!(step(&keys("=", "Equal", true, true)), None);
        let mut alt_gr = keys("0", "Digit0", true, false);
        alt_gr.alt = true;
        assert_eq!(step(&alt_gr), None);
        // Existing app shortcuts: quick switcher and shortcut help.
        assert_eq!(step(&keys("k", "KeyK", true, false)), None);
        assert_eq!(step(&keys("/", "Slash", true, false)), None);
        assert_eq!(step(&keys("1", "Digit1", true, false)), None);
    }

    #[test]
    fn only_recorded_app_shortcuts_take_zoom_keys() {
        let defaults = AppShortcuts::default();
        // German layout: "-" is on the Slash key, the default help chord.
        let german_minus = keys("-", "Slash", true, false);
        assert_eq!(step(&german_minus), Some(Step::Out));
        assert!(defaults.command(&german_minus, false).is_some());
        assert!(!yields(&defaults, &german_minus, false));
        let custom = AppShortcuts {
            quick_switcher: "CmdOrCtrl+Equal".into(),
            ..Default::default()
        };
        assert!(yields(&custom, &keys("=", "Equal", true, false), false));
        assert!(!yields(&custom, &keys("0", "Digit0", true, false), false));
    }

    #[test]
    fn zoom_steps_through_levels_within_bounds() {
        assert_eq!(apply(100, Step::In), 110);
        assert_eq!(apply(100, Step::Out), 90);
        assert_eq!(apply(175, Step::In), 200);
        assert_eq!(apply(200, Step::In), 200);
        assert_eq!(apply(50, Step::Out), 50);
        assert_eq!(apply(67, Step::Out), 50);
        assert_eq!(apply(150, Step::Reset), 100);
        // Saved values snap to a level; out-of-range ones reset.
        assert_eq!(snap(112), 110);
        assert_eq!(snap(0), DEFAULT);
        assert_eq!(snap(900), DEFAULT);
        assert_eq!(apply(112, Step::In), 125);
    }
}
