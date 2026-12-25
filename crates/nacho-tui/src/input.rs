use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputBuffer {
    text: String,
    cursor: usize,
    dirty: bool,
}

impl InputBuffer {
    pub fn from_initial(value: &str) -> Self {
        let text = value.to_owned();
        let cursor = text.len();
        Self {
            text,
            cursor,
            dirty: false,
        }
    }

    pub fn sync_external(&mut self, value: &str) {
        if self.text == value {
            self.dirty = false;
        } else if !self.dirty {
            self.text = value.to_owned();
            self.cursor = self.text.len();
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.dirty = false;
    }

    pub fn insert_char(&mut self, ch: char) {
        let idx = self.clamp_cursor();
        self.text.insert(idx, ch);
        self.finish_edit(idx + ch.len_utf8());
    }

    pub fn insert_str(&mut self, value: &str) {
        let idx = self.clamp_cursor();
        self.text.insert_str(idx, value);
        self.finish_edit(idx + value.len());
    }

    pub fn backspace(&mut self) {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return;
        }
        if let Some(prev) = prev_grapheme_boundary(&self.text, idx) {
            self.text.drain(prev..idx);
            self.finish_edit(prev);
        }
    }

    pub fn delete(&mut self) {
        let idx = self.clamp_cursor();
        if idx >= self.text.len() {
            return;
        }
        if let Some(next) = next_grapheme_boundary(&self.text, idx) {
            self.text.drain(idx..next);
            self.finish_edit(idx);
        }
    }

    pub fn delete_word_back(&mut self) {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return;
        }
        let prefix = &self.text[..idx];
        let trimmed = prefix.trim_end();
        let start = trimmed.trim_end_matches(|c: char| !c.is_whitespace()).len();
        self.text.drain(start..idx);
        self.finish_edit(start);
    }

    pub fn clear_to_start(&mut self) {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return;
        }
        self.text.drain(..idx);
        self.cursor = 0;
        self.dirty = true;
    }

    pub fn move_left(&mut self) {
        let idx = self.clamp_cursor();
        if let Some(prev) = prev_grapheme_boundary(&self.text, idx) {
            self.cursor = prev;
        }
    }

    pub fn move_right(&mut self) {
        let idx = self.clamp_cursor();
        if let Some(next) = next_grapheme_boundary(&self.text, idx) {
            self.cursor = next;
        }
    }

    pub fn move_line(&mut self, down: bool) {
        let (line, _) = self.cursor_line_col();
        let target = if down { line + 1 } else { line.saturating_sub(1) };
        let column = self.text[..self.cursor].rsplit('\n').next().unwrap_or_default().graphemes(true).count();
        let mut start = 0;
        for (index, row) in self.text.split('\n').enumerate() {
            if index == target {
                self.cursor = start + row.grapheme_indices(true).nth(column).map_or(row.len(), |(i, _)| i);
                return;
            }
            start += row.len() + 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.len();
    }

    pub fn cursor_line_col(&self) -> (usize, usize) {
        let idx = self.cursor.min(self.text.len());
        let prefix = &self.text[..idx];
        let line = prefix.matches('\n').count();
        let line_start = prefix.rfind('\n').map_or(0, |pos| pos + 1);
        let col = UnicodeWidthStr::width(&prefix[line_start..]);
        (line, col)
    }

    pub fn masked_text(&self) -> String {
        "•".repeat(self.text.graphemes(true).count())
    }

    pub fn masked_cursor_col(&self) -> usize {
        self.text[..self.cursor].graphemes(true).count()
    }

    fn finish_edit(&mut self, pos: usize) {
        let mut cursor = GraphemeCursor::new(pos, self.text.len(), true);
        self.cursor = if cursor.is_boundary(&self.text, 0) == Ok(true) {
            pos
        } else {
            cursor
                .next_boundary(&self.text, 0)
                .ok()
                .flatten()
                .unwrap_or(self.text.len())
        };
        self.dirty = true;
    }

    fn clamp_cursor(&mut self) -> usize {
        if self.cursor > self.text.len() || !self.text.is_char_boundary(self.cursor) {
            self.cursor = self.text.len();
        }
        self.cursor
    }
}

fn prev_grapheme_boundary(text: &str, idx: usize) -> Option<usize> {
    text[..idx]
        .grapheme_indices(true)
        .next_back()
        .map(|(pos, _)| pos)
}

fn next_grapheme_boundary(text: &str, idx: usize) -> Option<usize> {
    Some(idx + text[idx..].graphemes(true).next()?.len())
}
