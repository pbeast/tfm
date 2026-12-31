//! The command palette: a list of all commands with a search. Drawing is in `draw`, and what the
//! commands do is in `app`.

use crate::commands::{Action, COMMANDS, UserCommand};
use crate::input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

#[derive(Default)]
pub struct Palette {
    input: TextInput,
    focus: usize,
    /// Rows of the list on the screen; kept up to date by drawing.
    pub page: usize,
}

pub enum PaletteAction {
    Run(Action),
    Close,
}

/// What clicking a row sends. Nobody can type these characters.
const FIRST_ROW: u32 = 0xE000;

impl Palette {
    pub fn input(&self) -> &TextInput {
        &self.input
    }

    pub fn focus(&self) -> usize {
        self.focus
    }

    /// All commands but the palette itself.
    pub fn all() -> impl Iterator<Item = &'static UserCommand> {
        COMMANDS.iter().filter(|c| c.action != Action::Palette)
    }

    /// The commands whose name contains every typed word.
    pub fn matches(&self) -> Vec<&'static UserCommand> {
        let text = self.input.text().to_lowercase();
        Self::all()
            .filter(|c| {
                let name = c.name.to_lowercase();
                text.split_whitespace().all(|word| name.contains(word))
            })
            .collect()
    }

    pub fn click_key(row: usize) -> KeyCode {
        KeyCode::Char(char::from_u32(FIRST_ROW + row as u32).unwrap_or_default())
    }

    pub fn insert(&mut self, text: &str) {
        self.input.insert(text);
        self.focus = 0;
    }

    /// Edits the search or moves the focus, or returns what else the key does.
    pub fn key(&mut self, key: KeyEvent) -> Option<PaletteAction> {
        let matches = self.matches();
        let last = matches.len().saturating_sub(1);
        let page = self.page.max(2) - 1;
        let run = |row: usize| matches.get(row).map(|c| PaletteAction::Run(c.action));
        match key.code {
            KeyCode::Esc => return Some(PaletteAction::Close),
            KeyCode::Enter => return run(self.focus),
            KeyCode::Up => self.focus = self.focus.saturating_sub(1),
            KeyCode::Down => self.focus = (self.focus + 1).min(last),
            KeyCode::PageUp => self.focus = self.focus.saturating_sub(page),
            KeyCode::PageDown => self.focus = (self.focus + page).min(last),
            code => {
                if let Some(row) = (0..matches.len()).find(|&row| Self::click_key(row) == code) {
                    return run(row);
                }
                let before = self.input.text().to_string();
                self.input.key(key);
                if self.input.text() != before {
                    self.focus = 0;
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&'static str> {
        let mut p = Palette::default();
        p.insert(text);
        p.matches().iter().map(|c| c.name).collect()
    }

    #[test]
    fn finds_words_in_any_order_and_case() {
        assert_eq!(found("hid"), ["Toggle hidden files"]);
        assert_eq!(found("  FILES toggle "), ["Toggle hidden files"]);
        assert_eq!(found("rename"), ["Move/Rename", "Rename in place"]);
        assert!(found("hidden nonsense").is_empty());
        assert_eq!(found("").len(), COMMANDS.len() - 1);
        assert_eq!(found("")[0], "Places");
    }

    #[test]
    fn the_focus_stays_in_the_list() {
        let mut p = Palette::default();
        p.key(KeyCode::Up.into());
        assert_eq!(p.focus(), 0);
        for _ in 0..100 {
            p.key(KeyCode::PageDown.into());
        }
        assert_eq!(p.focus(), COMMANDS.len() - 2);
        p.insert("copy");
        assert_eq!(p.focus(), 0);
        p.insert("nonsense");
        p.key(KeyCode::Down.into());
        assert_eq!(p.focus(), 0);
        assert!(p.key(KeyCode::Enter.into()).is_none());
    }
}
