//! A single-line text field, used by the command line and dialogs.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    text: String,
    /// Byte offset, always on a character boundary.
    cursor: usize,
    /// Typing replaces the whole prefilled text until the cursor is moved.
    fresh: bool,
}

impl TextInput {
    pub fn prefilled(text: impl Into<String>) -> Self {
        let text = text.into();
        TextInput { cursor: text.len(), fresh: !text.is_empty(), text }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn before_cursor(&self) -> &str {
        &self.text[..self.cursor]
    }

    /// The same field with every character hidden, to draw a password.
    pub fn masked(&self) -> TextInput {
        let hide = |s: &str| "•".repeat(s.chars().count());
        TextInput {
            text: hide(&self.text),
            cursor: hide(self.before_cursor()).len(),
            fresh: self.fresh,
        }
    }

    pub fn is_fresh(&self) -> bool {
        self.fresh
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
        self.fresh = false;
    }

    pub fn insert(&mut self, text: &str) {
        if self.fresh {
            self.set("");
        }
        // A pasted line break must not run a command.
        let clean: String = text
            .trim_end_matches(['\r', '\n'])
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    fn previous(&self) -> usize {
        self.before_cursor().char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    /// Handles an editing key. Returns false if the key means nothing here.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let command = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char(c) if !command => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Char('y') if key.modifiers == KeyModifiers::CONTROL => self.set(""),
            KeyCode::Backspace if self.fresh => self.set(""),
            KeyCode::Backspace => {
                let p = self.previous();
                self.text.drain(p..self.cursor);
                self.cursor = p;
            }
            KeyCode::Delete => {
                let n = self.next();
                self.text.drain(self.cursor..n);
            }
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            _ => return false,
        }
        self.fresh = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_unicode() {
        let mut i = TextInput::default();
        i.insert("aé日");
        i.key(KeyCode::Left.into());
        i.key(KeyCode::Backspace.into());
        assert_eq!((i.text(), i.before_cursor()), ("a日", "a"));
        i.key(KeyCode::Delete.into());
        assert_eq!(i.text(), "a");
    }

    #[test]
    fn typing_replaces_prefilled_text_but_moving_keeps_it() {
        let mut i = TextInput::prefilled("/tmp");
        i.key(KeyCode::Char('x').into());
        assert_eq!(i.text(), "x");
        let mut i = TextInput::prefilled("/tmp");
        i.key(KeyCode::End.into());
        i.key(KeyCode::Char('x').into());
        assert_eq!(i.text(), "/tmpx");
    }

    #[test]
    fn a_masked_field_keeps_the_cursor() {
        let mut i = TextInput::default();
        i.insert("aé日");
        i.key(KeyCode::Left.into());
        assert_eq!((i.masked().text(), i.masked().before_cursor()), ("•••", "••"));
    }

    #[test]
    fn paste_has_no_line_breaks() {
        let mut i = TextInput::default();
        i.insert("a\nb\n");
        assert_eq!(i.text(), "a b");
    }
}
