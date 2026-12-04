//! Text document with cursor, editing operations and undo/redo history.
//!
//! The editing model follows NanoRust's `buffer`/`edit` split (MIT, see
//! `LICENSE-NANORUST`): every user action records a group of [`Edit`] values
//! that can be reverted exactly, so undo/redo never has to clone whole files
//! (important for the 768 KiB app arena). The port replaces `std::path` and
//! file I/O with plain strings and the [`crate::fileio`] layer.
use alloc::string::String;
use alloc::vec::Vec;

/// Maximum number of undo steps kept in memory.
pub const MAX_UNDO: usize = 256;

/// Cursor position: `row`/`col` are 0-based indices into the line vector and
/// the line's character vector (not bytes), `desired_col` keeps the column
/// when moving vertically over shorter lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub desired_col: usize,
}

/// One reversible edit of the document text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    InsertChar { row: usize, col: usize, ch: char },
    DeleteChar { row: usize, col: usize, ch: char },
    SplitLine { row: usize, col: usize },
    JoinLines { row: usize, col: usize },
    InsertLine { row: usize, content: Vec<char> },
    DeleteLine { row: usize, content: Vec<char> },
}

/// A text document: lines, cursor, modification flag, cut buffer and history.
pub struct Document {
    lines: Vec<Vec<char>>,
    cursor: Cursor,
    path: Option<String>,
    modified: bool,
    final_newline: bool,
    undo: Vec<Vec<Edit>>,
    redo: Vec<Vec<Edit>>,
    cut: Vec<Vec<char>>,
    auto_indent: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    /// A new, empty document with one empty line.
    pub fn new() -> Self {
        Self {
            lines: alloc::vec![Vec::new()],
            cursor: Cursor::default(),
            path: None,
            modified: false,
            final_newline: false,
            undo: Vec::new(),
            redo: Vec::new(),
            cut: Vec::new(),
            auto_indent: true,
        }
    }

    /// Load text (LF separated, CRLF tolerated) into a fresh document.
    pub fn from_text(text: &str) -> Self {
        let final_newline = text.ends_with('\n');
        let mut lines: Vec<Vec<char>> = text
            .split('\n')
            .map(|line| line.trim_end_matches('\r').chars().collect())
            .collect();
        if final_newline && lines.len() > 1 {
            lines.pop();
        }
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        Self {
            lines,
            cursor: Cursor::default(),
            path: None,
            modified: false,
            final_newline,
            undo: Vec::new(),
            redo: Vec::new(),
            cut: Vec::new(),
            auto_indent: true,
        }
    }

    /// Render the document as text, preserving the trailing-newline state.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            for ch in line {
                out.push(*ch);
            }
        }
        let empty = self.lines.len() == 1 && self.lines[0].is_empty();
        if self.final_newline && !empty {
            out.push('\n');
        }
        out
    }

    /// Document contents in bytes (UTF-8).
    pub fn to_bytes(&self) -> Vec<u8> {
        self.to_text().into_bytes()
    }

    /// Approximate size in bytes, for the app's file-size limit.
    pub fn byte_len(&self) -> usize {
        let mut total = self.lines.len().saturating_sub(1);
        for line in &self.lines {
            for ch in line {
                total += ch.len_utf8();
            }
        }
        total
    }

    pub fn lines(&self) -> &[Vec<char>] {
        &self.lines
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, row: usize) -> Option<&[char]> {
        self.lines.get(row).map(Vec::as_slice)
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    pub fn set_path(&mut self, path: Option<String>) {
        self.path = path;
    }

    pub fn modified(&self) -> bool {
        self.modified
    }

    pub fn mark_clean(&mut self) {
        self.modified = false;
    }

    pub fn mark_modified(&mut self) {
        self.modified = true;
    }

    pub fn set_auto_indent(&mut self, enabled: bool) {
        self.auto_indent = enabled;
    }

    pub fn auto_indent(&self) -> bool {
        self.auto_indent
    }

    pub fn set_cursor(&mut self, row: usize, col: usize) {
        self.cursor.row = row.min(self.lines.len().saturating_sub(1));
        self.cursor.col = col.min(self.lines[self.cursor.row].len());
        self.cursor.desired_col = self.cursor.col;
    }

    /// Replace the whole content (open/new) and reset history.
    pub fn reset(&mut self, text: &str, path: Option<String>) {
        *self = Self::from_text(text);
        self.path = path;
    }

    // ------------------------------------------------------------------
    // Editing
    // ------------------------------------------------------------------

    fn push_group(&mut self, group: Vec<Edit>) {
        if group.is_empty() {
            return;
        }
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(group);
        self.redo.clear();
        self.modified = true;
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' || ch == '\r' {
            self.enter();
            return;
        }
        let (row, col) = (self.cursor.row, self.cursor.col);
        self.lines[row].insert(col, ch);
        self.cursor.col += 1;
        self.cursor.desired_col = self.cursor.col;
        self.push_group(alloc::vec![Edit::InsertChar { row, col, ch }]);
    }

    /// Insert a string; embedded newlines split lines like pressing Enter.
    pub fn insert_text(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' {
                self.enter();
            } else if ch != '\r' {
                self.insert_char(ch);
            }
        }
    }

    /// Split the current line (Enter), optionally auto-indenting with the
    /// leading whitespace of the current line.
    pub fn enter(&mut self) {
        let (row, col) = (self.cursor.row, self.cursor.col);
        let indent: Vec<char> = if self.auto_indent {
            self.lines[row]
                .iter()
                .take_while(|ch| **ch == ' ' || **ch == '\t')
                .copied()
                .collect()
        } else {
            Vec::new()
        };
        let after = self.lines[row].split_off(col);
        self.lines.insert(row + 1, after);
        let mut group = alloc::vec![Edit::SplitLine { row, col }];
        let mut new_col = 0;
        for (index, ch) in indent.iter().enumerate() {
            self.lines[row + 1].insert(index, *ch);
            group.push(Edit::InsertChar {
                row: row + 1,
                col: index,
                ch: *ch,
            });
            new_col = index + 1;
        }
        self.cursor.row = row + 1;
        self.cursor.col = new_col;
        self.cursor.desired_col = new_col;
        self.push_group(group);
    }

    pub fn backspace(&mut self) {
        if self.cursor.col > 0 {
            let (row, col) = (self.cursor.row, self.cursor.col);
            let ch = self.lines[row].remove(col - 1);
            self.cursor.col -= 1;
            self.cursor.desired_col = self.cursor.col;
            self.push_group(alloc::vec![Edit::DeleteChar {
                row,
                col: col - 1,
                ch
            }]);
        } else if self.cursor.row > 0 {
            let row = self.cursor.row - 1;
            let previous_len = self.lines[row].len();
            let tail = self.lines.remove(row + 1);
            self.lines[row].extend(tail);
            self.cursor.row = row;
            self.cursor.col = previous_len;
            self.cursor.desired_col = previous_len;
            self.push_group(alloc::vec![Edit::JoinLines {
                row,
                col: previous_len,
            }]);
        }
    }

    pub fn delete(&mut self) {
        let (row, col) = (self.cursor.row, self.cursor.col);
        if col < self.lines[row].len() {
            let ch = self.lines[row].remove(col);
            self.push_group(alloc::vec![Edit::DeleteChar { row, col, ch }]);
        } else if row + 1 < self.lines.len() {
            let join_col = self.lines[row].len();
            let tail = self.lines.remove(row + 1);
            self.lines[row].extend(tail);
            self.push_group(alloc::vec![Edit::JoinLines { row, col: join_col }]);
        }
    }

    /// Cut the current line (Ctrl+K in nano). The line is kept in the cut
    /// buffer for [`Document::paste`].
    pub fn cut_line(&mut self) {
        let row = self.cursor.row;
        let content = self.lines[row].clone();
        self.cut = alloc::vec![content.clone()];
        if self.lines.len() == 1 {
            // Never remove the last line: clear it with char edits instead.
            let mut group = Vec::new();
            for _ in 0..content.len() {
                let ch = self.lines[0].remove(0);
                group.push(Edit::DeleteChar { row: 0, col: 0, ch });
            }
            self.cursor.col = 0;
            self.cursor.desired_col = 0;
            self.push_group(group);
            return;
        }
        self.lines.remove(row);
        let row = row.min(self.lines.len() - 1);
        self.cursor.row = row;
        self.cursor.col = 0;
        self.cursor.desired_col = 0;
        self.push_group(alloc::vec![Edit::DeleteLine { row, content }]);
    }

    /// Paste the cut buffer at the cursor line (Ctrl+U in nano).
    pub fn paste(&mut self) {
        if self.cut.is_empty() {
            return;
        }
        let mut group = Vec::new();
        let start = self.cursor.row;
        for (offset, content) in self.cut.clone().iter().enumerate() {
            let row = start + offset;
            self.lines.insert(row, content.clone());
            group.push(Edit::InsertLine {
                row,
                content: content.clone(),
            });
        }
        self.cursor.row = start + self.cut.len() - 1;
        self.cursor.col = 0;
        self.cursor.desired_col = 0;
        self.push_group(group);
    }

    // ------------------------------------------------------------------
    // Undo / redo
    // ------------------------------------------------------------------

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo.pop() else {
            return false;
        };
        for edit in group.iter().rev() {
            revert(&mut self.lines, edit);
        }
        self.redo.push(group);
        self.modified = true;
        self.clamp_cursor();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo.pop() else {
            return false;
        };
        for edit in &group {
            apply(&mut self.lines, edit);
        }
        self.undo.push(group);
        self.modified = true;
        self.clamp_cursor();
        true
    }

    fn clamp_cursor(&mut self) {
        self.cursor.row = self.cursor.row.min(self.lines.len().saturating_sub(1));
        self.cursor.col = self.cursor.col.min(self.lines[self.cursor.row].len());
        self.cursor.desired_col = self.cursor.col;
    }

    // ------------------------------------------------------------------
    // Cursor movement
    // ------------------------------------------------------------------

    pub fn move_left(&mut self) {
        if self.cursor.col > 0 {
            self.cursor.col -= 1;
            self.cursor.desired_col = self.cursor.col;
        } else if self.cursor.row > 0 {
            self.cursor.row -= 1;
            self.cursor.col = self.lines[self.cursor.row].len();
            self.cursor.desired_col = self.cursor.col;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor.col < self.lines[self.cursor.row].len() {
            self.cursor.col += 1;
            self.cursor.desired_col = self.cursor.col;
        } else if self.cursor.row + 1 < self.lines.len() {
            self.cursor.row += 1;
            self.cursor.col = 0;
            self.cursor.desired_col = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor.row > 0 {
            self.cursor.row -= 1;
            self.cursor.col = self
                .cursor
                .desired_col
                .min(self.lines[self.cursor.row].len());
        }
    }

    pub fn move_down(&mut self) {
        if self.cursor.row + 1 < self.lines.len() {
            self.cursor.row += 1;
            self.cursor.col = self
                .cursor
                .desired_col
                .min(self.lines[self.cursor.row].len());
        }
    }

    pub fn move_home(&mut self) {
        self.cursor.col = 0;
        self.cursor.desired_col = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor.col = self.lines[self.cursor.row].len();
        self.cursor.desired_col = self.cursor.col;
    }

    pub fn page_up(&mut self, rows: usize) {
        self.cursor.row = self.cursor.row.saturating_sub(rows);
        self.cursor.col = self
            .cursor
            .desired_col
            .min(self.lines[self.cursor.row].len());
    }

    pub fn page_down(&mut self, rows: usize) {
        self.cursor.row = (self.cursor.row + rows).min(self.lines.len() - 1);
        self.cursor.col = self
            .cursor
            .desired_col
            .min(self.lines[self.cursor.row].len());
    }

    // ------------------------------------------------------------------
    // Search and replace
    // ------------------------------------------------------------------

    /// Find `query` at or after `from`, wrapping around the end of the file.
    pub fn find_from(
        &self,
        query: &str,
        from: (usize, usize),
        case_sensitive: bool,
    ) -> Option<(usize, usize)> {
        if query.is_empty() {
            return None;
        }
        let needle: Vec<char> = query.chars().collect();
        let row_count = self.lines.len();
        let (start_row, start_col) = (from.0.min(row_count - 1), from.1);
        for step in 0..=row_count {
            let row = (start_row + step) % row_count;
            let begin = if step == 0 {
                start_col.min(self.lines[row].len())
            } else {
                0
            };
            if let Some(col) = find_in_line(&self.lines[row], &needle, begin, case_sensitive) {
                return Some((row, col));
            }
        }
        None
    }

    /// Find the next occurrence after the cursor.
    pub fn find_next(&self, query: &str, case_sensitive: bool) -> Option<(usize, usize)> {
        let cursor = self.cursor;
        if let Some(found) = self.find_from(
            query,
            (
                cursor.row,
                (cursor.col + 1).min(self.lines[cursor.row].len()),
            ),
            case_sensitive,
        ) {
            return Some(found);
        }
        self.find_from(query, (0, 0), case_sensitive)
    }

    /// Replace the next occurrence at/after the cursor; returns true on a hit.
    pub fn replace_current(&mut self, query: &str, replacement: &str) -> bool {
        let Some((row, col)) = self.find_from(query, (self.cursor.row, self.cursor.col), false)
        else {
            return false;
        };
        self.replace_at(row, col, query, replacement);
        true
    }

    fn replace_at(&mut self, row: usize, col: usize, query: &str, replacement: &str) {
        let needle: Vec<char> = query.chars().collect();
        let mut group = Vec::new();
        for _ in 0..needle.len() {
            if col < self.lines[row].len() {
                let ch = self.lines[row].remove(col);
                group.push(Edit::DeleteChar { row, col, ch });
            }
        }
        for (index, ch) in replacement.chars().enumerate() {
            self.lines[row].insert(col + index, ch);
            group.push(Edit::InsertChar {
                row,
                col: col + index,
                ch,
            });
        }
        self.cursor.row = row;
        self.cursor.col = col + replacement.chars().count();
        self.cursor.desired_col = self.cursor.col;
        self.push_group(group);
    }

    /// Replace every occurrence; returns the number of replacements.
    pub fn replace_all(&mut self, query: &str, replacement: &str) -> usize {
        if query.is_empty() {
            return 0;
        }
        let mut count = 0;
        let mut from = (0usize, 0usize);
        let mut guard = 0;
        while let Some((row, col)) = self.find_from(query, from, false) {
            self.replace_at(row, col, query, replacement);
            count += 1;
            from = (row, col + replacement.chars().count());
            guard += 1;
            if guard > 10_000 {
                break;
            }
        }
        count
    }
}

fn find_in_line(
    line: &[char],
    needle: &[char],
    from: usize,
    case_sensitive: bool,
) -> Option<usize> {
    if needle.is_empty() || needle.len() > line.len() {
        return None;
    }
    let last = line.len() - needle.len();
    for start in from..=last {
        let hit = needle.iter().enumerate().all(|(offset, needle_ch)| {
            let line_ch = line[start + offset];
            if case_sensitive {
                line_ch == *needle_ch
            } else {
                line_ch.eq_ignore_ascii_case(needle_ch)
            }
        });
        if hit {
            return Some(start);
        }
    }
    None
}

/// Apply one edit to the line vector.
fn apply(lines: &mut Vec<Vec<char>>, edit: &Edit) {
    match edit {
        Edit::InsertChar { row, col, ch } => {
            if let Some(line) = lines.get_mut(*row) {
                line.insert((*col).min(line.len()), *ch);
            }
        }
        Edit::DeleteChar { row, col, .. } => {
            if let Some(line) = lines.get_mut(*row) {
                if *col < line.len() {
                    line.remove(*col);
                }
            }
        }
        Edit::SplitLine { row, col } => {
            if *row < lines.len() {
                let cut = (*col).min(lines[*row].len());
                let tail = lines[*row].split_off(cut);
                lines.insert(*row + 1, tail);
            }
        }
        Edit::JoinLines { row, .. } => {
            if *row + 1 < lines.len() {
                let tail = lines.remove(*row + 1);
                lines[*row].extend(tail);
            }
        }
        Edit::InsertLine { row, content } => {
            lines.insert((*row).min(lines.len()), content.clone());
        }
        Edit::DeleteLine { row, .. } => {
            if *row < lines.len() && lines.len() > 1 {
                lines.remove(*row);
            }
        }
    }
}

/// Revert one edit (the inverse operation).
fn revert(lines: &mut Vec<Vec<char>>, edit: &Edit) {
    match edit {
        Edit::InsertChar { row, col, .. } => {
            if let Some(line) = lines.get_mut(*row) {
                if *col < line.len() {
                    line.remove(*col);
                }
            }
        }
        Edit::DeleteChar { row, col, ch } => {
            if let Some(line) = lines.get_mut(*row) {
                line.insert((*col).min(line.len()), *ch);
            }
        }
        Edit::SplitLine { row, col } => {
            if *row + 1 < lines.len() {
                let tail = lines.remove(*row + 1);
                lines[*row].extend(tail);
                let _ = col;
            }
        }
        Edit::JoinLines { row, col } => {
            if *row < lines.len() {
                let offset = (*col).min(lines[*row].len());
                let tail = lines[*row].split_off(offset);
                lines.insert(*row + 1, tail);
            }
        }
        Edit::InsertLine { row, .. } => {
            if *row < lines.len() && lines.len() > 1 {
                lines.remove(*row);
            }
        }
        Edit::DeleteLine { row, content } => {
            lines.insert((*row).min(lines.len()), content.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::from_text(text)
    }

    #[test]
    fn text_roundtrip_keeps_trailing_newline_state() {
        for text in ["", "a", "a\n", "a\nb", "a\nb\n", "a\n\nb\n"] {
            let document = doc(text);
            assert_eq!(document.to_text(), text, "roundtrip for {text:?}");
        }
    }

    #[test]
    fn typing_and_cursor_movement() {
        let mut d = doc("");
        d.insert_text("hello");
        assert_eq!(d.to_text(), "hello");
        d.move_home();
        d.insert_char('>');
        assert_eq!(d.to_text(), ">hello");
        d.move_end();
        d.insert_char('!');
        assert_eq!(d.to_text(), ">hello!");
        assert_eq!(d.cursor().col, 7);
    }

    #[test]
    fn enter_splits_and_autoindents() {
        let mut d = doc("    fn main() {}");
        d.set_cursor(0, 4);
        d.insert_text("x");
        d.enter();
        assert_eq!(d.to_text(), "    x\n    fn main() {}");
        assert_eq!(d.cursor().row, 1);
        assert_eq!(d.cursor().col, 4);
    }

    #[test]
    fn backspace_joins_lines_and_delete_joins_forward() {
        let mut d = doc("ab\ncd");
        d.set_cursor(1, 0);
        d.backspace();
        assert_eq!(d.to_text(), "abcd");
        assert_eq!(d.cursor().col, 2);

        let mut d = doc("ab\ncd");
        d.set_cursor(0, 2);
        d.delete();
        assert_eq!(d.to_text(), "abcd");
    }

    #[test]
    fn vertical_movement_keeps_desired_column() {
        let mut d = doc("long line\nx\nlonger line");
        d.set_cursor(0, 8);
        d.move_down();
        assert_eq!(d.cursor().col, 1);
        d.move_down();
        assert_eq!(d.cursor().col, 8);
    }

    #[test]
    fn cut_and_paste_line() {
        let mut d = doc("one\ntwo\nthree");
        d.set_cursor(1, 0);
        d.cut_line();
        assert_eq!(d.to_text(), "one\nthree");
        d.paste();
        assert_eq!(d.to_text(), "one\ntwo\nthree");
    }

    #[test]
    fn undo_redo_restores_each_action() {
        let mut d = doc("abc");
        d.set_cursor(0, 3);
        d.insert_char('d');
        d.enter();
        assert_eq!(d.to_text(), "abcd\n");
        assert!(d.undo());
        assert_eq!(d.to_text(), "abcd");
        assert!(d.undo());
        assert_eq!(d.to_text(), "abc");
        assert!(d.redo());
        assert_eq!(d.to_text(), "abcd");
        assert!(d.redo());
        assert_eq!(d.to_text(), "abcd\n");
    }

    #[test]
    fn undo_after_cut_restores_the_line() {
        let mut d = doc("one\ntwo");
        d.set_cursor(0, 0);
        d.cut_line();
        assert_eq!(d.to_text(), "two");
        assert!(d.undo());
        assert_eq!(d.to_text(), "one\ntwo");
    }

    #[test]
    fn search_wraps_and_is_case_insensitive() {
        let d = doc("Alpha\nbeta\nalpha");
        assert_eq!(d.find_from("alpha", (1, 0), false), Some((2, 0)));
        assert_eq!(d.find_from("alpha", (2, 1), false), Some((0, 0)));
        assert_eq!(d.find_from("alpha", (0, 0), true), Some((2, 0)));
        assert_eq!(d.find_from("gamma", (0, 0), false), None);
    }

    #[test]
    fn replace_current_and_all() {
        let mut d = doc("foo bar foo\nfoo");
        assert!(d.replace_current("foo", "baz"));
        assert_eq!(d.to_text(), "baz bar foo\nfoo");
        let count = d.replace_all("foo", "qux");
        assert_eq!(count, 2);
        assert_eq!(d.to_text(), "baz bar qux\nqux");
    }

    #[test]
    fn replace_supports_undo() {
        let mut d = doc("aaa");
        d.replace_current("a", "bb");
        assert_eq!(d.to_text(), "bbaa");
        assert!(d.undo());
        assert_eq!(d.to_text(), "aaa");
    }

    #[test]
    fn history_is_bounded() {
        let mut d = doc("");
        for _ in 0..(MAX_UNDO + 20) {
            d.insert_char('x');
        }
        let count = d.line(0).unwrap().len();
        assert_eq!(count, MAX_UNDO + 20);
        let mut steps = 0;
        while d.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO);
    }

    #[test]
    fn byte_len_matches_utf8() {
        let mut d = doc("äöü");
        assert_eq!(d.byte_len(), 6);
        d.insert_text("x");
        assert_eq!(d.byte_len(), 7);
    }
}
