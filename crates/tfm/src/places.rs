//! The menu of favorite folders and volumes. Drawing is in `draw`, and what the choices do is in
//! `app`.

use crate::app::expand_home;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use tfm_core::config::Favorite;
use tfm_core::platform::Volume;

/// The rows are the favorites, then the volumes, and then the SFTP servers.
pub struct Places {
    /// Where the chosen folder is shown (0 is the left one).
    pub panel: usize,
    pub favorites: Vec<Favorite>,
    pub volumes: Vec<Volume>,
    pub focus: usize,
    /// Why something is missing from the menu.
    pub problems: Vec<String>,
}

pub enum PlacesAction {
    Open(PathBuf),
    Servers,
    /// Make the panel's folder a favorite.
    Add,
    Rename(Favorite),
    Remove(Favorite),
    Move {
        favorite: Favorite,
        down: bool,
    },
    Close,
}

/// What clicking a row sends, since not every row has a key. Nobody can type these characters.
const FIRST_ROW: u32 = 0xE000;

pub fn click_key(row: usize) -> KeyCode {
    KeyCode::Char(char::from_u32(FIRST_ROW + row as u32).unwrap_or_default())
}

/// The reverse of [`click_key`].
pub fn clicked_row(c: char) -> Option<usize> {
    let private = ('\u{E000}'..='\u{F8FF}').contains(&c);
    private.then(|| (u32::from(c) - FIRST_ROW) as usize)
}

impl Places {
    fn len(&self) -> usize {
        self.servers_row() + 1
    }

    pub fn servers_row(&self) -> usize {
        self.favorites.len() + self.volumes.len()
    }

    /// Digits for favorites and letters for volumes, so that a new favorite changes no other key.
    pub fn hotkey(&self, row: usize) -> Option<char> {
        if row == self.servers_row() {
            return Some('0');
        }
        let Some(i) = row.checked_sub(self.favorites.len()) else {
            return ('1'..='9').nth(row);
        };
        let volume = self.volumes.get(i)?;
        if cfg!(windows) {
            volume.name.chars().next().map(|c| c.to_ascii_lowercase())
        } else {
            ('a'..='z').nth(i)
        }
    }

    fn open(&self, row: usize) -> Option<PlacesAction> {
        if row == self.servers_row() {
            return Some(PlacesAction::Servers);
        }
        let path = match row.checked_sub(self.favorites.len()) {
            None => expand_home(&self.favorites[row].path),
            Some(i) => self.volumes.get(i)?.path.clone(),
        };
        Some(PlacesAction::Open(path))
    }

    /// Moves the focus, or returns what else the key does.
    pub fn key(&mut self, key: KeyEvent) -> Option<PlacesAction> {
        let favorite = self.favorites.get(self.focus).cloned();
        let n = self.len().max(1);
        // With Ctrl, terminals differ in how they report capitals.
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        match (key.code, key.modifiers) {
            (KeyCode::Char('x' | 'X'), _) if ctrl => return favorite.map(PlacesAction::Rename),
            (KeyCode::Char('d' | 'D'), _) if ctrl => return favorite.map(PlacesAction::Remove),
            (KeyCode::F(6), KeyModifiers::NONE) => {
                return favorite.map(PlacesAction::Rename);
            }
            (KeyCode::F(8), KeyModifiers::NONE) => {
                return favorite.map(PlacesAction::Remove);
            }
            (KeyCode::Up | KeyCode::Down, KeyModifiers::SHIFT) => {
                let down = key.code == KeyCode::Down;
                return favorite.map(|favorite| PlacesAction::Move { favorite, down });
            }
            // A shortcut pressed twice, such as Ctrl+Z, must not choose anything.
            (_, m) if m.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {}
            (KeyCode::Up | KeyCode::Left | KeyCode::BackTab, _) => {
                self.focus = (self.focus + n - 1) % n;
            }
            (KeyCode::Down | KeyCode::Right | KeyCode::Tab, _) => {
                self.focus = (self.focus + 1) % n;
            }
            (KeyCode::Enter, _) => return self.open(self.focus),
            (KeyCode::Esc, _) => return Some(PlacesAction::Close),
            (KeyCode::Char('+'), _) => return Some(PlacesAction::Add),
            (KeyCode::Char(c), _) => {
                let typed = Some(c.to_ascii_lowercase());
                let row = (0..self.len()).find(|&row| self.hotkey(row) == typed);
                return self.open(clicked_row(c).or(row)?);
            }
            _ => {}
        }
        None
    }
}
