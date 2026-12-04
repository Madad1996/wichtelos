//! Interactive line editor: echo, cursor movement, history, tab completion and
//! the Ctrl shortcuts (Ctrl+C, Ctrl+L, Ctrl+D).
//!
//! The editor is platform independent: it reads [`Key`] events through
//! [`TextIo::poll_key`] and writes plain ASCII plus a small, fixed set of ANSI
//! escape sequences. No external crates, `no_std` + `alloc`.
//!
//! Escape sequences used (the backends have to understand these):
//! * `\x1b[D` / `\x1b[C` - cursor one cell left / right
//! * `\r\x1b[K` - carriage return, erase from cursor to end of line (redraw)
//! * `\x1b[2J\x1b[H` - clear screen and home the cursor (Ctrl+L)
//!
//! Contract: [`LineEditor::read_line`] reads keys until Enter and returns the
//! edited line (owned), or `None` if the session should continue without
//! executing anything (Ctrl+C, Ctrl+D on an empty line).
use alloc::string::String;
use alloc::vec::Vec;

use crate::io::{Key, TextIo};

/// Maximum number of history entries kept by the editor.
pub const MAX_HISTORY: usize = 64;

/// Line editor state: durable history/completions plus the current prompt.
#[derive(Default)]
pub struct LineEditor {
    history: Vec<String>,
    completions: Vec<String>,
    prompt: String,
}

impl LineEditor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the prompt string the editor redraws (e.g. `"rkos:/> "`).
    pub fn set_prompt(&mut self, prompt: &str) {
        self.prompt.clear();
        self.prompt.push_str(prompt);
    }

    /// Install the known command names used for Tab completion.
    pub fn set_completions(&mut self, names: Vec<String>) {
        let mut names = names;
        names.sort();
        names.dedup();
        self.completions = names;
    }

    /// Currently known command names (sorted).
    pub fn completions(&self) -> &[String] {
        &self.completions
    }

    /// Previous lines, oldest first, at most [`MAX_HISTORY`] entries.
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Forget all history entries.
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Read one line from the terminal.
    ///
    /// Echoes input, supports Backspace/Delete, Left/Right/Home/End, history via
    /// Up/Down, Tab completion, Ctrl+C (discard, `None`), Ctrl+L (clear screen)
    /// and Ctrl+D on an empty line (`None`).
    pub fn read_line(&mut self, io: &mut dyn TextIo) -> Option<String> {
        self.read_line_with(io, &mut |_, _, _| Vec::new())
    }

    /// Read one line with a host-provided Tab completion source.
    ///
    /// `complete(line, token, first_word)` returns candidate replacements for
    /// the token under the cursor. Empty candidates fall back to the static
    /// [`LineEditor::set_completions`] list for the first word. The shell uses
    /// this to complete command names, tools and file paths.
    pub fn read_line_with(
        &mut self,
        io: &mut dyn TextIo,
        complete: &mut dyn FnMut(&str, &str, bool) -> Vec<String>,
    ) -> Option<String> {
        let mut buf: Vec<char> = Vec::new();
        let mut cursor: usize = 0;
        // `Some(i)` while browsing history, `None` while editing a fresh line.
        let mut hist: Option<usize> = None;
        // The fresh line is kept here while browsing history.
        let mut draft: Vec<char> = Vec::new();

        loop {
            match normalize_key(next_key(io)) {
                Key::Enter => {
                    io.write(b"\r\n");
                    let line: String = buf.iter().collect();
                    self.remember(&line);
                    return Some(line);
                }
                Key::Interrupt => {
                    io.write(b"^C\r\n");
                    return None;
                }
                Key::CtrlD => {
                    if buf.is_empty() {
                        io.write(b"\r\n");
                        return None;
                    }
                }
                Key::CtrlL => {
                    io.write(b"\x1b[2J\x1b[H");
                    self.redraw(io, &buf, cursor);
                }
                Key::Char(c) => {
                    if c.is_control() {
                        continue;
                    }
                    buf.insert(cursor, c);
                    cursor += 1;
                    // Write the inserted character first, then the tail behind it.
                    write_char(io, c);
                    let tail = buf.len() - cursor;
                    if tail > 0 {
                        for ch in &buf[cursor..] {
                            write_char(io, *ch);
                        }
                        move_left(io, tail);
                    }
                    hist = None;
                }
                Key::Backspace => {
                    if cursor > 0 {
                        buf.remove(cursor - 1);
                        cursor -= 1;
                        io.write(b"\x08");
                        let tail = buf.len() - cursor;
                        if tail == 0 {
                            io.write(b" \x08");
                        } else {
                            for ch in &buf[cursor..] {
                                write_char(io, *ch);
                            }
                            io.write(b" ");
                            move_left(io, tail + 1);
                        }
                    }
                    hist = None;
                }
                Key::Delete => {
                    if cursor < buf.len() {
                        buf.remove(cursor);
                        let tail = buf.len() - cursor;
                        for ch in &buf[cursor..] {
                            write_char(io, *ch);
                        }
                        io.write(b" ");
                        move_left(io, tail + 1);
                    }
                    hist = None;
                }
                Key::Left => {
                    if cursor > 0 {
                        cursor -= 1;
                        io.write(b"\x1b[D");
                    }
                }
                Key::Right => {
                    if cursor < buf.len() {
                        cursor += 1;
                        io.write(b"\x1b[C");
                    }
                }
                Key::Home => {
                    move_left(io, cursor);
                    cursor = 0;
                }
                Key::End => {
                    move_right(io, buf.len() - cursor);
                    cursor = buf.len();
                }
                Key::Up => {
                    if self.history.is_empty() {
                        continue;
                    }
                    let next = match hist {
                        None => {
                            draft = buf.clone();
                            self.history.len() - 1
                        }
                        Some(0) => 0,
                        Some(i) => i - 1,
                    };
                    hist = Some(next);
                    buf = self.history[next].chars().collect();
                    cursor = buf.len();
                    self.redraw(io, &buf, cursor);
                }
                Key::Down => {
                    let Some(i) = hist else {
                        continue;
                    };
                    if i + 1 < self.history.len() {
                        hist = Some(i + 1);
                        buf = self.history[i + 1].chars().collect();
                    } else {
                        hist = None;
                        buf = draft.clone();
                    }
                    cursor = buf.len();
                    self.redraw(io, &buf, cursor);
                }
                Key::Tab => self.complete(io, &mut buf, &mut cursor, complete),
                Key::Escape
                | Key::Unknown
                | Key::F(_)
                | Key::PageUp
                | Key::PageDown
                | Key::CtrlR => {}
            }
        }
    }

    /// Store a line in history (no empty lines, no direct duplicates).
    fn remember(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(line) {
            return;
        }
        if self.history.len() >= MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(String::from(line));
    }

    /// Redraw prompt and buffer, then place the cursor at byte-safe char index.
    fn redraw(&self, io: &mut dyn TextIo, buf: &[char], cursor: usize) {
        io.write(b"\r\x1b[K");
        io.write(self.prompt.as_bytes());
        for c in buf {
            write_char(io, *c);
        }
        move_left(io, buf.len().saturating_sub(cursor));
    }

    /// Complete the current word via the provider, falling back to the static
    /// command list for the first word.
    ///
    /// A single match is inserted; several matches are extended to their
    /// longest common prefix, or listed if that makes no progress. Directories
    /// (candidates ending in `/`) do not get a trailing space.
    fn complete(
        &self,
        io: &mut dyn TextIo,
        buf: &mut Vec<char>,
        cursor: &mut usize,
        provider: &mut dyn FnMut(&str, &str, bool) -> Vec<String>,
    ) {
        let mut start = *cursor;
        while start > 0 && !buf[start - 1].is_whitespace() {
            start -= 1;
        }
        let first_word = buf[..start].iter().all(|ch| ch.is_whitespace());
        let token: String = buf[start..*cursor].iter().collect();
        let line: String = buf.iter().collect();
        let mut matches: Vec<String> = provider(&line, &token, first_word);
        if matches.is_empty() && first_word {
            matches = self
                .completions
                .iter()
                .filter(|name| name.starts_with(&token))
                .cloned()
                .collect();
        }
        matches.retain(|candidate| candidate.starts_with(&token));
        matches.sort();
        matches.dedup();
        match matches.len() {
            0 => {}
            1 => {
                let mut word = matches[0].clone();
                if !word.ends_with('/') {
                    word.push(' ');
                }
                let word_len = word.chars().count();
                replace_span(buf, start, *cursor, &word);
                *cursor = start + word_len;
                self.redraw(io, buf, *cursor);
            }
            _ => {
                let lcp = longest_common_prefix(&matches);
                if lcp.chars().count() > token.chars().count() {
                    let new_cursor = start + lcp.chars().count();
                    replace_span(buf, start, *cursor, &lcp);
                    *cursor = new_cursor;
                    self.redraw(io, buf, *cursor);
                } else {
                    io.write(b"\r\n");
                    for (index, name) in matches.iter().enumerate() {
                        if index > 0 {
                            io.write(b"  ");
                        }
                        io.write(name.as_bytes());
                    }
                    io.write(b"\r\n");
                    self.redraw(io, buf, *cursor);
                }
            }
        }
    }
}

/// Fetch the next key, blocking (spinning) until the backend has one.
fn next_key(io: &mut dyn TextIo) -> Key {
    loop {
        if let Some(key) = io.poll_key() {
            return key;
        }
        core::hint::spin_loop();
    }
}

/// Map control characters some backends deliver as plain `Char` onto our keys.
fn normalize_key(key: Key) -> Key {
    match key {
        Key::Char('\t') => Key::Tab,
        Key::Char('\r') | Key::Char('\n') => Key::Enter,
        Key::Char('\x08') | Key::Char('\x7f') => Key::Backspace,
        Key::Char('\x03') => Key::Interrupt,
        Key::Char('\x04') => Key::CtrlD,
        Key::Char('\x0c') => Key::CtrlL,
        other => other,
    }
}

/// Replace `buf[start..end]` with the characters of `word`.
fn replace_span(buf: &mut Vec<char>, start: usize, end: usize, word: &str) {
    let mut new_buf: Vec<char> = buf[..start].to_vec();
    new_buf.extend(word.chars());
    new_buf.extend_from_slice(&buf[end..]);
    *buf = new_buf;
}

/// Longest common prefix of all matches (as a `String`).
fn longest_common_prefix(matches: &[String]) -> String {
    let first = &matches[0];
    let mut end = first.chars().count();
    for other in &matches[1..] {
        let common = first
            .chars()
            .zip(other.chars())
            .take_while(|(a, b)| a == b)
            .count();
        if common < end {
            end = common;
        }
    }
    first.chars().take(end).collect()
}

fn write_char(io: &mut dyn TextIo, c: char) {
    let mut tmp = [0u8; 4];
    io.write(c.encode_utf8(&mut tmp).as_bytes());
}

fn move_left(io: &mut dyn TextIo, n: usize) {
    for _ in 0..n {
        io.write(b"\x1b[D");
    }
}

fn move_right(io: &mut dyn TextIo, n: usize) {
    for _ in 0..n {
        io.write(b"\x1b[C");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    /// Test backend: a fixed key queue plus a byte log of everything written.
    struct MockIo {
        keys: alloc::collections::VecDeque<Key>,
        out: Vec<u8>,
    }

    impl MockIo {
        fn new(keys: Vec<Key>) -> Self {
            Self {
                keys: keys.into(),
                out: Vec::new(),
            }
        }

        fn from_text(text: &str) -> Self {
            let mut keys: Vec<Key> = text.chars().map(Key::Char).collect();
            keys.push(Key::Enter);
            Self::new(keys)
        }

        fn output(&self) -> String {
            String::from_utf8_lossy(&self.out).into_owned()
        }
    }

    impl TextIo for MockIo {
        fn write(&mut self, bytes: &[u8]) {
            self.out.extend_from_slice(bytes);
        }

        fn poll_key(&mut self) -> Option<Key> {
            assert!(
                !self.keys.is_empty(),
                "read_line asked for more keys than the test provided"
            );
            self.keys.pop_front()
        }
    }

    fn editor() -> LineEditor {
        let mut editor = LineEditor::new();
        editor.set_prompt("> ");
        editor
    }

    #[test]
    fn echo_and_enter() {
        let mut ed = editor();
        let mut io = MockIo::from_text("abc");
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("abc"));
        assert_eq!(io.output(), "abc\r\n");
        assert_eq!(ed.history(), &[String::from("abc")]);
    }

    #[test]
    fn empty_line_is_not_stored_in_history() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![Key::Enter]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some(""));
        assert!(ed.history().is_empty());
    }

    #[test]
    fn backspace_echoes_and_erases() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![
            Key::Char('a'),
            Key::Char('b'),
            Key::Backspace,
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("a"));
        assert_eq!(io.output(), "ab\x08 \x08\r\n");
    }

    #[test]
    fn backspace_in_the_middle_redraws_the_tail() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![
            Key::Char('a'),
            Key::Char('b'),
            Key::Char('c'),
            Key::Left,
            Key::Backspace,
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("ac"));
        // "abc", one left move, then erase 'b', redraw "c", erase, cursor back.
        assert_eq!(io.output(), "abc\x1b[D\x08c \x1b[D\x1b[D\r\n");
    }

    #[test]
    fn insert_at_cursor_position() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![
            Key::Char('a'),
            Key::Char('c'),
            Key::Left,
            Key::Char('b'),
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("abc"));
        assert_eq!(io.output(), "ac\x1b[Dbc\x1b[D\r\n");
    }

    #[test]
    fn delete_removes_the_character_under_the_cursor() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![
            Key::Char('a'),
            Key::Char('b'),
            Key::Char('c'),
            Key::Left,
            Key::Left,
            Key::Delete,
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("ac"));
    }

    #[test]
    fn home_and_end_move_the_cursor() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![
            Key::Char('a'),
            Key::Char('b'),
            Key::Home,
            Key::Char('x'),
            Key::End,
            Key::Char('y'),
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("xaby"));
    }

    #[test]
    fn history_up_returns_previous_line() {
        let mut ed = editor();
        let mut first = MockIo::from_text("ls");
        assert_eq!(ed.read_line(&mut first).as_deref(), Some("ls"));

        let mut second = MockIo::new(vec![Key::Up, Key::Enter]);
        assert_eq!(ed.read_line(&mut second).as_deref(), Some("ls"));
        // The recalled line is redrawn with prompt.
        assert!(second.output().contains("\r\x1b[K> ls\r\n"));
        // A duplicate must not create a second entry.
        assert_eq!(ed.history().len(), 1);
    }

    #[test]
    fn history_up_twice_and_down_restores_draft() {
        let mut ed = editor();
        let mut first = MockIo::from_text("one");
        ed.read_line(&mut first);
        let mut second = MockIo::from_text("two");
        ed.read_line(&mut second);

        let mut browse = MockIo::new(vec![
            Key::Up,
            Key::Up,
            Key::Down,
            Key::Char('!'),
            Key::Enter,
            // `hist` stays on the newer entry; draft only returns below.
        ]);
        assert_eq!(ed.read_line(&mut browse).as_deref(), Some("two!"));

        // Up loads "two", Down returns to the empty draft line, then "x".
        let mut browse2 = MockIo::new(vec![Key::Char('x'), Key::Up, Key::Down, Key::Enter]);
        assert_eq!(ed.read_line(&mut browse2).as_deref(), Some("x"));
    }

    #[test]
    fn history_is_limited_and_skips_consecutive_duplicates() {
        let mut ed = editor();
        for i in 0..(MAX_HISTORY + 5) {
            let text = format!("cmd{i}");
            let mut io = MockIo::from_text(&text);
            ed.read_line(&mut io);
        }
        assert_eq!(ed.history().len(), MAX_HISTORY);
        assert_eq!(ed.history()[0], "cmd5");
        assert_eq!(ed.history()[MAX_HISTORY - 1], "cmd68");

        for _ in 0..3 {
            let mut io = MockIo::from_text("same");
            ed.read_line(&mut io);
        }
        assert_eq!(ed.history().iter().filter(|l| *l == "same").count(), 1);
    }

    #[test]
    fn ctrl_c_discards_the_line() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![Key::Char('a'), Key::Char('b'), Key::Interrupt]);
        assert_eq!(ed.read_line(&mut io), None);
        assert_eq!(io.output(), "ab^C\r\n");
        assert!(ed.history().is_empty());

        // The next line starts empty again.
        let mut next = MockIo::new(vec![Key::Enter]);
        assert_eq!(ed.read_line(&mut next).as_deref(), Some(""));
    }

    #[test]
    fn ctrl_d_ends_on_empty_line_and_is_ignored_otherwise() {
        let mut ed = editor();
        let mut empty = MockIo::new(vec![Key::CtrlD]);
        assert_eq!(ed.read_line(&mut empty), None);

        let mut with_text = MockIo::new(vec![Key::Char('a'), Key::CtrlD, Key::Enter]);
        assert_eq!(ed.read_line(&mut with_text).as_deref(), Some("a"));
    }

    #[test]
    fn ctrl_l_clears_the_screen_and_redraws() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![Key::Char('a'), Key::Char('b'), Key::CtrlL, Key::Enter]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("ab"));
        let out = io.output();
        assert!(out.contains("\x1b[2J\x1b[H"));
        let after = out.split("\x1b[2J\x1b[H").nth(1).unwrap();
        assert!(after.starts_with("\r\x1b[K> ab"));
    }

    #[test]
    fn tab_completes_a_unique_command_with_trailing_space() {
        let mut ed = editor();
        ed.set_completions(vec![String::from("help"), String::from("version")]);
        let mut io = MockIo::new(vec![Key::Char('h'), Key::Char('e'), Key::Tab, Key::Enter]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("help "));
        assert!(io.output().ends_with("> help \r\n"));
    }

    #[test]
    fn tab_extends_to_the_longest_common_prefix() {
        let mut ed = editor();
        ed.set_completions(vec![String::from("help"), String::from("hello")]);
        let mut io = MockIo::new(vec![Key::Char('h'), Key::Char('e'), Key::Tab, Key::Enter]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("hel"));
        assert!(io.output().ends_with("> hel\r\n"));
    }

    #[test]
    fn tab_lists_ambiguous_candidates() {
        let mut ed = editor();
        ed.set_completions(vec![
            String::from("help"),
            String::from("hello"),
            String::from("version"),
        ]);
        let mut io = MockIo::new(vec![
            Key::Char('h'),
            Key::Char('e'),
            Key::Tab, // extends to "hel"
            Key::Tab, // no further progress: list
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("hel"));
        let out = io.output();
        // Sorted order: "hello" < "help" (fourth char 'l' < 'p').
        assert!(out.contains("\r\nhello  help\r\n"), "out={out:?}");
    }

    #[test]
    fn tab_does_nothing_without_matches_or_for_later_arguments() {
        let mut ed = editor();
        ed.set_completions(vec![String::from("help")]);

        let mut no_match = MockIo::new(vec![Key::Char('z'), Key::Tab, Key::Enter]);
        assert_eq!(ed.read_line(&mut no_match).as_deref(), Some("z"));
        assert_eq!(no_match.output(), "z\r\n");

        let mut argument = MockIo::new(vec![
            Key::Char('e'),
            Key::Char('c'),
            Key::Char('h'),
            Key::Char('o'),
            Key::Char(' '),
            Key::Char('h'),
            Key::Tab,
            Key::Enter,
        ]);
        assert_eq!(ed.read_line(&mut argument).as_deref(), Some("echo h"));
        assert_eq!(argument.output(), "echo h\r\n");
    }

    #[test]
    fn completions_are_sorted_and_deduplicated() {
        let mut ed = LineEditor::new();
        ed.set_completions(vec![
            String::from("version"),
            String::from("help"),
            String::from("help"),
        ]);
        assert_eq!(
            ed.completions(),
            &[String::from("help"), String::from("version")]
        );
    }

    #[test]
    fn normalize_key_maps_control_characters() {
        assert_eq!(normalize_key(Key::Char('\t')), Key::Tab);
        assert_eq!(normalize_key(Key::Char('\r')), Key::Enter);
        assert_eq!(normalize_key(Key::Char('\x7f')), Key::Backspace);
        assert_eq!(normalize_key(Key::Char('\x03')), Key::Interrupt);
        assert_eq!(normalize_key(Key::Char('\x04')), Key::CtrlD);
        assert_eq!(normalize_key(Key::Char('\x0c')), Key::CtrlL);
        assert_eq!(normalize_key(Key::Char('a')), Key::Char('a'));
    }

    #[test]
    fn non_ascii_characters_are_inserted_and_counted() {
        let mut ed = editor();
        let mut io = MockIo::new(vec![Key::Char('a'), Key::Char('ä'), Key::Left, Key::Enter]);
        assert_eq!(ed.read_line(&mut io).as_deref(), Some("aä"));
        assert!(io.output().contains("\x1b[D\r\n"));
    }

    #[test]
    fn longest_common_prefix_helper() {
        let a = String::from("help");
        let b = String::from("hello");
        let c = String::from("helm");
        assert_eq!(
            longest_common_prefix(&[a.clone(), b.clone(), c.clone()]),
            "hel"
        );
        let d = String::from("help");
        assert_eq!(longest_common_prefix(&[a, d]), "help");
    }
}
