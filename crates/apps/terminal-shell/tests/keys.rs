use rkos_terminal::Key;
use rkos_terminal_shell::key_from_code;

#[test]
fn direct_char_extension_and_linux_specials() {
    assert_eq!(key_from_code(0x8000 | b'l' as u16, 0), Some(Key::Char('l')));
    assert_eq!(key_from_code(0x8000 | b'/' as u16, 0), Some(Key::Char('/')));
    assert_eq!(key_from_code(28, 0), Some(Key::Enter));
    assert_eq!(key_from_code(14, 0), Some(Key::Backspace));
    assert_eq!(key_from_code(103, 0), Some(Key::Up));
    assert_eq!(key_from_code(108, 0), Some(Key::Down));
    assert_eq!(key_from_code(105, 0), Some(Key::Left));
    assert_eq!(key_from_code(106, 0), Some(Key::Right));
    assert_eq!(key_from_code(999, 0), None);
}

#[test]
fn unshifted_linux_letters_and_ctrl_shortcuts() {
    assert_eq!(key_from_code(16, 0), Some(Key::Char('q')));
    assert_eq!(key_from_code(30, 0), Some(Key::Char('a')));
    assert_eq!(key_from_code(44, 0), Some(Key::Char('z')));
    assert_eq!(key_from_code(98, 0), Some(Key::Char('/')));
    assert_eq!(key_from_code(57, 0), Some(Key::Char(' ')));
    assert_eq!(key_from_code(46, 0x04), Some(Key::Interrupt));
    assert_eq!(key_from_code(38, 0x04), Some(Key::CtrlL));
}
