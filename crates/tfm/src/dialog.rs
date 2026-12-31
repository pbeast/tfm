//! Dialog state. Drawing is in `draw`, and what the choices do is in `app`.

use crate::input::TextInput;
use crate::palette::Palette;
use crate::places::Places;
use crate::servers::{ServerForm, Servers};
use crate::transfer::TransferDialog;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use tfm_core::config::{Favorite, Server};
use tfm_core::git::{Changed, Section};
use tfm_core::mask::MaskMode;
use tfm_core::ops::{Answer, OpKind};
use tfm_core::panel::SortKey;
use tfm_core::theme::Theme;
use tfm_core::update::Version;

pub type JobId = u64;

pub enum Dialog {
    Input(InputDialog),
    Transfer(TransferDialog),
    Choice(Choice),
    Progress(JobId),
    /// The list of an archive is being read.
    Opening,
    /// The user is waiting for a server.
    Connecting,
    /// GitHub is being asked for the latest version.
    CheckingUpdates,
    Secret(SecretDialog),
    Palette(Palette),
    Settings(Settings),
    Places(Places),
    Servers(Servers),
    ServerForm(Box<ServerForm>),
}

pub struct Settings {
    pub focus: SettingsFocus,
    /// The theme to go back to when cancelled, because choosing one shows it at once.
    pub before: Option<Theme>,
    /// Whether to look for new versions, once saved.
    pub check_for_updates: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsFocus {
    Theme,
    Updates,
    Save,
    Cancel,
}

/// What a key in the settings does, other than moving the focus.
pub enum SettingsAction {
    /// The next theme, or the previous one.
    Theme {
        back: bool,
    },
    Save,
    Cancel,
}

impl Settings {
    pub fn key(&mut self, key: KeyEvent) -> Option<SettingsAction> {
        use SettingsFocus::{Cancel, Save, Theme, Updates};
        // A shortcut such as Ctrl+C must not press a button.
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return None;
        }
        match key.code {
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Theme => Updates,
                    Updates => Save,
                    Save => Cancel,
                    Cancel => Theme,
                }
            }
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Theme => Cancel,
                    Updates => Theme,
                    Save => Updates,
                    Cancel => Save,
                }
            }
            KeyCode::Up => {
                self.focus = match self.focus {
                    Theme => Save,
                    Updates => Theme,
                    Save | Cancel => Updates,
                }
            }
            KeyCode::Down => {
                self.focus = match self.focus {
                    Theme => Updates,
                    Updates => Save,
                    Save | Cancel => Theme,
                }
            }
            KeyCode::Left | KeyCode::Right if self.focus == Theme => {
                return Some(SettingsAction::Theme { back: key.code == KeyCode::Left });
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if self.focus == Updates => {
                self.check_for_updates = !self.check_for_updates;
            }
            // Also what clicking the line sends.
            KeyCode::Char('n' | 'N') => {
                self.focus = Updates;
                self.check_for_updates = !self.check_for_updates;
            }
            KeyCode::Left | KeyCode::Right => {
                self.focus = if self.focus == Save { Cancel } else { Save };
            }
            // What clicking the arrows sends.
            KeyCode::Char(c @ ('<' | '>')) => {
                self.focus = Theme;
                return Some(SettingsAction::Theme { back: c == '<' });
            }
            KeyCode::Enter if self.focus == Cancel => return Some(SettingsAction::Cancel),
            KeyCode::Enter | KeyCode::Char('s' | 'S') => return Some(SettingsAction::Save),
            KeyCode::Esc | KeyCode::Char('c' | 'C') => return Some(SettingsAction::Cancel),
            _ => {}
        }
        None
    }
}

pub struct InputDialog {
    pub title: String,
    pub label: String,
    pub input: TextInput,
    pub purpose: Purpose,
}

/// A question of ssh whose answer nobody should see.
pub struct SecretDialog {
    pub title: String,
    pub lines: Vec<String>,
    pub input: TextInput,
    /// Whether to save the answer, if that is possible.
    pub save: Option<bool>,
}

pub enum Purpose {
    /// A new name or place for one item.
    Rename(PathBuf),
    MakeDir,
    Mask {
        mode: MaskMode,
        folders: bool,
    },
    /// A new name for the destination of a conflict.
    ConflictName(JobId),
    /// A new name for a favorite, in the menu for a panel.
    FavoriteName {
        panel: usize,
        favorite: Favorite,
    },
    ViewerSearch,
    /// The password of an archive that a job adds files to.
    JobPassword(JobId),
    /// For an archive, to show a folder in it.
    Password {
        archive: PathBuf,
        path: PathBuf,
    },
}

/// A message with buttons, or a menu when `vertical`.
pub struct Choice {
    pub title: String,
    pub lines: Vec<String>,
    pub buttons: Vec<Button>,
    pub focus: usize,
    pub vertical: bool,
    pub danger: bool,
}

pub struct Button {
    pub label: String,
    pub hotkey: char,
    pub reply: Reply,
}

#[derive(Clone)]
pub enum Reply {
    Close,
    Start(OpKind, Vec<PathBuf>),
    Answer(JobId, Answer),
    AskName(JobId),
    /// Connect to a server, and then let the job try again.
    Reconnect(JobId, String),
    Sort(SortKey),
    /// Connect to a server with an unknown key.
    TrustServer,
    /// Remove tfm's settings and secrets for a server.
    RemoveServer(Box<Server>),
    /// Back to the list of servers, to the one with this name.
    Servers {
        panel: usize,
        from_places: bool,
        name: String,
    },
    /// Install this version of tfm.
    Update(Version),
    /// Stage these files of a repository, although one has conflict markers.
    GitStage(PathBuf, Section, Vec<Changed>),
    GitCommitAll,
    /// Push the branch to a remote that doesn't have it.
    GitPublish(String),
    Quit,
}

pub fn button(label: impl Into<String>, hotkey: char, reply: Reply) -> Button {
    Button { label: label.into(), hotkey, reply }
}

impl Choice {
    pub fn message(title: &str, text: String) -> Choice {
        Choice {
            title: title.into(),
            lines: vec![text],
            buttons: vec![button("OK", 'o', Reply::Close)],
            focus: 0,
            vertical: false,
            danger: true,
        }
    }

    /// A message that isn't about a problem.
    pub fn info(title: &str, text: String) -> Choice {
        Choice { danger: false, ..Choice::message(title, text) }
    }

    /// Moves the focus, or returns the chosen button's reply.
    pub fn key(&mut self, key: KeyEvent) -> Option<Reply> {
        let n = self.buttons.len();
        match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => self.focus = (self.focus + n - 1) % n,
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => self.focus = (self.focus + 1) % n,
            KeyCode::Enter => return Some(self.buttons[self.focus].reply.clone()),
            KeyCode::Esc => {
                let mut replies = self.buttons.iter().map(|b| &b.reply);
                let back = replies.find(|r| matches!(r, Reply::Servers { .. }));
                return Some(back.cloned().unwrap_or(Reply::Close));
            }
            // A shortcut pressed twice, such as Ctrl+C, must not press a button.
            KeyCode::Char(c)
                if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let c = c.to_ascii_lowercase();
                return self.buttons.iter().find(|b| b.hotkey == c).map(|b| b.reply.clone());
            }
            _ => {}
        }
        None
    }
}
