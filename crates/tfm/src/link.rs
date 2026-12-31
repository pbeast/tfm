//! The dialog for creating symbolic links.

use crate::dialog::{Navigation, Pressed, navigate};
use crate::input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFocus {
    Place,
    /// Whether the link has the full path.
    Path,
    Ok,
    Cancel,
}

pub struct LinkDialog {
    /// What the links lead to.
    pub sources: Vec<PathBuf>,
    pub label: String,
    /// The new link, or the folder for several.
    pub place: TextInput,
    /// Whether the links have the path from their folder instead of the full one.
    pub relative: bool,
    pub focus: LinkFocus,
    /// Why they can't be created.
    pub problem: Option<String>,
}

impl LinkDialog {
    pub fn new(
        sources: Vec<PathBuf>,
        label: String,
        place: &str,
        problem: Option<String>,
    ) -> LinkDialog {
        let (place, focus) = (TextInput::prefilled(place), LinkFocus::Place);
        LinkDialog { sources, label, place, relative: false, focus, problem }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Pressed> {
        use LinkFocus::{Cancel, Ok, Path, Place};
        self.problem = None;
        match navigate(&[Place, Path, Ok, Cancel], &mut self.focus, key) {
            Navigation::Pressed(button) => return Some(button),
            Navigation::Moved => return None,
            Navigation::Other => {}
        }
        let switch = key.code == KeyCode::Char('t') && key.modifiers == KeyModifiers::CONTROL
            || self.focus == Path
                && matches!(key.code, KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right);
        if switch {
            self.relative = !self.relative;
        } else if self.focus == Place {
            self.place.key(key);
        }
        None
    }
}
