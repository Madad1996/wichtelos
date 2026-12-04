//! Key mapping: platform keys to editor actions.
//!
//! NanoRust binds actions to `crossterm` key events. The port keeps the same
//! action set but maps it from [`rkos_terminal::Key`]. The runtime key enum is
//! currently limited to `Ctrl+C`/`Ctrl+L`/`Ctrl+D`; full `Ctrl+<letter>` and
//! `Alt+<letter>` are representable as [`NanoKey`] and unit-tested, and light
//! up as soon as the key backend forwards them (see `docs/APPS.md`).
use rkos_terminal::Key;

/// A key as the editor sees it: plain, control/alt chord or function key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NanoKey {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    PageUp,
    PageDown,
    /// `Ctrl+<char>` (ASCII letter or punctuation such as `\`).
    Ctrl(char),
    /// `Alt+<char>`.
    Alt(char),
    /// `F1`..`F12`.
    F(u8),
    Unknown,
}

/// Editable actions (everything except plain text input).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Insert(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Save,
    SaveAs,
    Open,
    Search,
    SearchNext,
    Replace,
    Cut,
    Paste,
    Undo,
    Redo,
    Help,
    ToggleWrap,
    ToggleNumbers,
    ToggleAutoIndent,
    ToggleView,
    Quit,
    Cancel,
    New,
}

/// Translate one key into an editor action (`None` = ignore).
pub fn action_for(key: NanoKey) -> Option<Action> {
    match key {
        NanoKey::Char(ch) => Some(Action::Insert(ch)),
        NanoKey::Enter => Some(Action::Enter),
        NanoKey::Backspace => Some(Action::Backspace),
        NanoKey::Delete => Some(Action::Delete),
        NanoKey::Tab => Some(Action::Insert('\t')),
        NanoKey::Left => Some(Action::Left),
        NanoKey::Right => Some(Action::Right),
        NanoKey::Up => Some(Action::Up),
        NanoKey::Down => Some(Action::Down),
        NanoKey::Home => Some(Action::Home),
        NanoKey::End => Some(Action::End),
        NanoKey::PageUp => Some(Action::PageUp),
        NanoKey::PageDown => Some(Action::PageDown),
        NanoKey::Escape => Some(Action::Cancel),
        NanoKey::Ctrl(ch) => match ch.to_ascii_lowercase() {
            'o' => Some(Action::Save),
            'x' => Some(Action::Quit),
            'w' => Some(Action::Search),
            '\\' => Some(Action::Replace),
            'k' => Some(Action::Cut),
            'u' => Some(Action::Paste),
            'g' => Some(Action::Help),
            'a' => Some(Action::Home),
            'e' => Some(Action::End),
            'y' => Some(Action::PageUp),
            'v' => Some(Action::PageDown),
            'd' => Some(Action::Delete),
            'h' => Some(Action::Backspace),
            'n' => Some(Action::New),
            'r' => Some(Action::Open),
            _ => None,
        },
        NanoKey::Alt(ch) => match ch.to_ascii_lowercase() {
            'u' => Some(Action::Undo),
            'e' => Some(Action::Redo),
            'w' => Some(Action::ToggleWrap),
            'n' => Some(Action::ToggleNumbers),
            'i' => Some(Action::ToggleAutoIndent),
            'v' => Some(Action::ToggleView),
            _ => None,
        },
        NanoKey::F(number) => match number {
            1 => Some(Action::Help),
            2 => Some(Action::Save),
            3 => Some(Action::Search),
            4 => Some(Action::Replace),
            5 => Some(Action::Cut),
            6 => Some(Action::Paste),
            7 => Some(Action::Undo),
            8 => Some(Action::Redo),
            10 => Some(Action::Quit),
            _ => None,
        },
        NanoKey::Unknown => None,
    }
}

/// Convert the terminal key the app receives into a [`NanoKey`].
///
/// The runtime currently delivers no general `Ctrl+letter`/`Alt+letter`
/// chords; those map to [`NanoKey::Unknown`] and are handled through the Esc
/// menu instead. F-keys are reserved by the window manager and are not
/// forwarded to apps either.
pub fn nano_key_from(key: Key) -> NanoKey {
    match key {
        Key::Char(ch) => NanoKey::Char(ch),
        Key::Enter => NanoKey::Enter,
        Key::Backspace => NanoKey::Backspace,
        Key::Tab => NanoKey::Tab,
        Key::Escape => NanoKey::Escape,
        Key::Up => NanoKey::Up,
        Key::Down => NanoKey::Down,
        Key::Left => NanoKey::Left,
        Key::Right => NanoKey::Right,
        Key::Home => NanoKey::Home,
        Key::End => NanoKey::End,
        Key::PageUp => NanoKey::PageUp,
        Key::PageDown => NanoKey::PageDown,
        Key::Delete => NanoKey::Delete,
        // Ctrl+C (abort) and Ctrl+L (redraw) become cancel; Ctrl+D is nano's
        // "delete character".
        Key::Interrupt | Key::CtrlL => NanoKey::Escape,
        Key::CtrlD => NanoKey::Delete,
        // Ctrl+R is a desktop-global restart shortcut, never an editor key.
        Key::CtrlR => NanoKey::Unknown,
        Key::F(number) => NanoKey::F(number),
        Key::Unknown => NanoKey::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_shortcuts_match_nano() {
        assert_eq!(action_for(NanoKey::Ctrl('o')), Some(Action::Save));
        assert_eq!(action_for(NanoKey::Ctrl('O')), Some(Action::Save));
        assert_eq!(action_for(NanoKey::Ctrl('x')), Some(Action::Quit));
        assert_eq!(action_for(NanoKey::Ctrl('w')), Some(Action::Search));
        assert_eq!(action_for(NanoKey::Ctrl('\\')), Some(Action::Replace));
        assert_eq!(action_for(NanoKey::Ctrl('k')), Some(Action::Cut));
        assert_eq!(action_for(NanoKey::Ctrl('u')), Some(Action::Paste));
        assert_eq!(action_for(NanoKey::Ctrl('g')), Some(Action::Help));
    }

    #[test]
    fn alt_shortcuts_toggle_undo_redo_and_modes() {
        assert_eq!(action_for(NanoKey::Alt('u')), Some(Action::Undo));
        assert_eq!(action_for(NanoKey::Alt('e')), Some(Action::Redo));
        assert_eq!(action_for(NanoKey::Alt('w')), Some(Action::ToggleWrap));
        assert_eq!(action_for(NanoKey::Alt('n')), Some(Action::ToggleNumbers));
    }

    #[test]
    fn function_keys_are_fallbacks() {
        assert_eq!(action_for(NanoKey::F(1)), Some(Action::Help));
        assert_eq!(action_for(NanoKey::F(2)), Some(Action::Save));
        assert_eq!(action_for(NanoKey::F(10)), Some(Action::Quit));
        assert_eq!(action_for(NanoKey::F(12)), None);
    }

    #[test]
    fn terminal_keys_convert() {
        assert_eq!(nano_key_from(Key::Char('a')), NanoKey::Char('a'));
        assert_eq!(nano_key_from(Key::Enter), NanoKey::Enter);
        assert_eq!(nano_key_from(Key::Delete), NanoKey::Delete);
        assert_eq!(nano_key_from(Key::PageUp), NanoKey::PageUp);
        assert_eq!(nano_key_from(Key::PageDown), NanoKey::PageDown);
        assert_eq!(nano_key_from(Key::CtrlD), NanoKey::Delete);
        assert_eq!(nano_key_from(Key::Interrupt), NanoKey::Escape);
        assert_eq!(nano_key_from(Key::Tab), NanoKey::Tab);
        assert_eq!(nano_key_from(Key::F(1)), NanoKey::F(1));
        assert_eq!(nano_key_from(Key::Unknown), NanoKey::Unknown);
    }

    #[test]
    fn unbound_chords_are_ignored() {
        assert_eq!(action_for(NanoKey::Ctrl('z')), None);
        assert_eq!(action_for(NanoKey::Alt('q')), None);
    }
}
