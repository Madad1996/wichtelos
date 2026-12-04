//! Host tests for the TTY line discipline with a mock `TextIo` backend.
//!
//! The mock keeps both the input key queue and the output sink shared, so a
//! test can type keys, inspect the echo and read the completed line.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rkos_vfs::{Console, Key, TextIo, Tty};

#[derive(Clone, Default)]
struct Keys(Rc<RefCell<VecDeque<Key>>>);

impl Keys {
    fn new(keys: impl IntoIterator<Item = Key>) -> Self {
        Self(Rc::new(RefCell::new(keys.into_iter().collect())))
    }

    fn push(&self, key: Key) {
        self.0.borrow_mut().push_back(key);
    }
}

struct MockIo {
    keys: Keys,
    out: Rc<RefCell<Vec<u8>>>,
}

impl MockIo {
    fn new(keys: Keys, out: Rc<RefCell<Vec<u8>>>) -> Self {
        Self { keys, out }
    }
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.borrow_mut().extend_from_slice(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        self.keys.0.borrow_mut().pop_front()
    }
}

fn setup(initial: impl IntoIterator<Item = Key>) -> (Tty, Keys, Rc<RefCell<Vec<u8>>>) {
    let keys = Keys::new(initial);
    let out = Rc::new(RefCell::new(Vec::new()));
    let tty = Tty::nonblocking(Box::new(MockIo::new(keys.clone(), out.clone())));
    (tty, keys, out)
}

fn output(out: &Rc<RefCell<Vec<u8>>>) -> String {
    String::from_utf8(out.borrow().clone()).unwrap()
}

#[test]
fn echoes_typed_line_and_handles_backspace() {
    let (mut tty, _keys, out) = setup([
        Key::Char('a'),
        Key::Char('b'),
        Key::Backspace,
        Key::Char('c'),
        Key::Enter,
    ]);
    let mut buf = [0u8; 16];
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(
        &buf[..written],
        b"ac\n",
        "only the completed line is readable"
    );
    assert_eq!(output(&out), "ab\x08 \x08c\r\n");
    assert_eq!(tty.pending(), 0);
}

#[test]
fn canonical_input_waits_for_enter() {
    let (mut tty, keys, out) = setup([Key::Char('h'), Key::Char('i')]);
    let mut buf = [0u8; 16];
    assert_eq!(tty.read(&mut buf), Err(rkos_vfs::Errno::Again));
    assert_eq!(output(&out), "hi");
    assert_eq!(tty.current_line(), b"hi");

    keys.push(Key::Enter);
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"hi\n");
    assert_eq!(output(&out), "hi\r\n");
    assert_eq!(tty.current_line(), b"");
}

#[test]
fn ctrl_d_on_empty_line_reports_eof_once() {
    let (mut tty, _keys, _out) = setup([Key::CtrlD]);
    let mut buf = [0u8; 8];
    assert_eq!(tty.read(&mut buf).unwrap(), 0, "EOF");
    assert_eq!(tty.read(&mut buf), Err(rkos_vfs::Errno::Again));
}

#[test]
fn ctrl_d_with_pending_text_flushes_the_line() {
    let (mut tty, _keys, _out) = setup([Key::Char('x'), Key::CtrlD]);
    let mut buf = [0u8; 8];
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"x");
}

#[test]
fn ctrl_c_discards_the_line() {
    let (mut tty, _keys, out) = setup([Key::Char('x'), Key::Interrupt]);
    let mut buf = [0u8; 8];
    assert_eq!(tty.read(&mut buf), Err(rkos_vfs::Errno::Again));
    assert_eq!(tty.current_line(), b"");
    assert_eq!(output(&out), "x^C\r\n");
}

#[test]
fn output_translates_newlines_to_crlf() {
    let (mut tty, _keys, out) = setup([]);
    assert_eq!(tty.write(b"line\n").unwrap(), 5);
    assert_eq!(output(&out), "line\r\n");
    // A CRLF pair is not doubled.
    tty.write(b"\r\n").unwrap();
    assert_eq!(output(&out), "line\r\n\r\n");
}

#[test]
fn tab_and_utf8_are_kept() {
    let (mut tty, _keys, _out) = setup([Key::Tab, Key::Char('ä'), Key::Enter]);
    let mut buf = [0u8; 8];
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], "\tä\n".as_bytes());
    assert!(written >= 2);
}

#[test]
fn empty_read_buffer_and_empty_queue() {
    let (mut tty, _keys, _out) = setup([]);
    assert_eq!(tty.read(&mut []).unwrap(), 0);
    assert_eq!(tty.read(&mut [0u8; 4]), Err(rkos_vfs::Errno::Again));
    assert_eq!(tty.pending(), 0);
}

#[test]
fn left_right_home_end_edit_in_the_middle() {
    use rkos_vfs::WinSize;
    let _ = WinSize::new(24, 80);
    let (mut tty, _keys, _out) = setup([
        Key::Char('a'),
        Key::Char('b'),
        Key::Left,
        Key::Char('x'),
        Key::Home,
        Key::Char('y'),
        Key::End,
        Key::Char('z'),
        Key::Enter,
    ]);
    let mut buf = [0u8; 32];
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"yaxbz\n");
}

#[test]
fn delete_removes_the_character_under_the_cursor() {
    let (mut tty, _keys, _out) = setup([
        Key::Char('a'),
        Key::Char('b'),
        Key::Char('c'),
        Key::Home,
        Key::Right,
        Key::Delete,
        Key::Enter,
    ]);
    let mut buf = [0u8; 16];
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"ac\n");
}

#[test]
fn page_keys_move_the_cursor_by_one_screen_page() {
    let (mut tty, _keys, _out) = setup([]);
    tty.set_winsize(rkos_vfs::WinSize::new(2, 4)); // 8 characters per page
    let mut buf = [0u8; 64];
    for ch in "abcdefghijklmnopqrst".chars() {
        _keys.push(Key::Char(ch));
    }
    _keys.push(Key::Home);
    _keys.push(Key::PageDown); // cursor 8
    _keys.push(Key::Char('X'));
    _keys.push(Key::PageUp); // cursor 1
    _keys.push(Key::Char('Y'));
    _keys.push(Key::Enter);
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"aYbcdefghXijklmnopqrst\n");
}

#[test]
fn page_up_from_the_end_stops_at_the_page_boundary() {
    let (mut tty, _keys, _out) = setup([]);
    tty.set_winsize(rkos_vfs::WinSize::new(1, 8)); // 8 characters per page
    let mut buf = [0u8; 64];
    for ch in "abcdefghijklmnopqrst".chars() {
        _keys.push(Key::Char(ch));
    }
    _keys.push(Key::PageUp); // 20 - 8 = 12
    _keys.push(Key::Char('Z'));
    _keys.push(Key::Enter);
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"abcdefghijklZmnopqrst\n");
}

#[test]
fn page_up_at_line_start_is_a_no_op() {
    let (mut tty, _keys, _out) = setup([]);
    tty.set_winsize(rkos_vfs::WinSize::new(1, 8));
    let mut buf = [0u8; 16];
    _keys.push(Key::Home);
    _keys.push(Key::PageUp);
    _keys.push(Key::Char('a'));
    _keys.push(Key::Enter);
    let written = tty.read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"a\n");
}
