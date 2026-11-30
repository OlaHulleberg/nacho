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
        if !self.dirty && self.text != value {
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
        self.cursor = idx + ch.len_utf8();
        self.dirty = true;
    }

    pub fn insert_str(&mut self, value: &str) {
        let idx = self.clamp_cursor();
        self.text.insert_str(idx, value);
        self.cursor = idx + value.len();
        self.dirty = true;
    }

    pub fn backspace(&mut self) {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return;
        }
        if let Some(prev) = prev_char_boundary(&self.text, idx) {
            self.text.drain(prev..idx);
            self.cursor = prev;
            self.dirty = true;
        }
    }

    pub fn delete(&mut self) {
        let idx = self.clamp_cursor();
        if idx >= self.text.len() {
            return;
        }
        if let Some(next) = next_char_boundary(&self.text, idx) {
            self.text.drain(idx..next);
            self.dirty = true;
        }
    }

    pub fn delete_word_back(&mut self) {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return;
        }
        let prefix = &self.text[..idx];
        let trimmed = prefix.trim_end();
        let start = trimmed
            .rfind(char::is_whitespace)
            .map_or(0, |pos| pos + 1);
        self.text.drain(start..idx);
        self.cursor = start;
        self.dirty = true;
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
        if let Some(prev) = prev_char_boundary(&self.text, idx) {
            self.cursor = prev;
        }
    }

    pub fn move_right(&mut self) {
        let idx = self.clamp_cursor();
        if let Some(next) = next_char_boundary(&self.text, idx) {
            self.cursor = next;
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
        "•".repeat(self.text.chars().count())
    }

    fn clamp_cursor(&mut self) -> usize {
        if self.cursor > self.text.len() || !self.text.is_char_boundary(self.cursor) {
            self.cursor = self.text.len();
        }
        self.cursor
    }
}

fn prev_char_boundary(text: &str, idx: usize) -> Option<usize> {
    text[..idx].char_indices().next_back().map(|(pos, _)| pos)
}

fn next_char_boundary(text: &str, idx: usize) -> Option<usize> {
    let ch = text[idx..].chars().next()?;
    Some(idx + ch.len_utf8())
}
