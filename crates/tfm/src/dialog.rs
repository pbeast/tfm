//! Dialog state. Drawing is in `draw`, and what the choices do is in `app`.

use crate::input::TextInput;
use crate::link::LinkDialog;
use crate::palette::Palette;
use crate::places::{Places, click_key, clicked_row};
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
    Link(LinkDialog),
    Choice(Choice),
    Progress(JobId, ProgressFocus),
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
            KeyCode::Enter | KeyCode::Char(' ') if self.focus == Cancel => {
                return Some(SettingsAction::Cancel);
            }
            KeyCode::Char(' ') if self.focus == Save => return Some(SettingsAction::Save),
            KeyCode::Enter | KeyCode::Char('s' | 'S') => return Some(SettingsAction::Save),
            KeyCode::Esc | KeyCode::Char('c' | 'C') => return Some(SettingsAction::Cancel),
            _ => {}
        }
        None
    }
}

/// The button of a dialog that was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Ok,
    Cancel,
}

impl Pressed {
    /// What clicking the button sends, wherever the focus is.
    pub fn click_key(self) -> KeyCode {
        click_key(self as usize)
    }
}

/// What a key did in a dialog with OK and Cancel.
pub enum Navigation {
    Pressed(Pressed),
    Moved,
    /// It is for what has the focus.
    Other,
}

/// Handles the keys that work the same in every dialog with OK and Cancel. These are the last two
/// of the `stops`, which can have the focus.
pub fn navigate<T: Copy + PartialEq>(stops: &[T], focus: &mut T, key: KeyEvent) -> Navigation {
    let &[.., ok, cancel] = stops else { return Navigation::Other };
    let on_button = *focus == ok || *focus == cancel;
    let press =
        |focus: T| Navigation::Pressed(if focus == cancel { Pressed::Cancel } else { Pressed::Ok });
    let n = stops.len();
    let at = stops.iter().position(|s| s == focus).unwrap_or(0);
    *focus = match key.code {
        KeyCode::Esc => return Navigation::Pressed(Pressed::Cancel),
        KeyCode::Enter => return press(*focus),
        KeyCode::Char(' ') if on_button => return press(*focus),
        KeyCode::Char(c) if c == click_char(Pressed::Ok) => return press(ok),
        KeyCode::Char(c) if c == click_char(Pressed::Cancel) => return press(cancel),
        KeyCode::Left | KeyCode::Right if on_button => {
            if *focus == ok {
                cancel
            } else {
                ok
            }
        }
        // The buttons are side by side, so the arrows leave them.
        KeyCode::Up if on_button => stops[n.saturating_sub(3)],
        KeyCode::Down if on_button => stops[0],
        KeyCode::Tab | KeyCode::Down => stops[(at + 1) % n],
        KeyCode::BackTab | KeyCode::Up => stops[(at + n - 1) % n],
        _ => return Navigation::Other,
    };
    Navigation::Moved
}

fn click_char(button: Pressed) -> char {
    match button.click_key() {
        KeyCode::Char(c) => c,
        _ => '\0',
    }
}

/// What can have the focus in a dialog with one text field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFocus {
    Field,
    /// Whether to select, deselect or invert.
    Mode,
    Folders,
    /// Whether to save a password.
    Save,
    Ok,
    Cancel,
}

pub struct InputDialog {
    pub title: String,
    pub label: String,
    pub input: TextInput,
    pub purpose: Purpose,
    pub focus: InputFocus,
}

impl InputDialog {
    /// What clicking the mode sends.
    pub fn mode_key() -> KeyCode {
        click_key(2)
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Pressed> {
        use InputFocus::{Cancel, Field, Folders, Mode, Ok};
        let mut stops = vec![Field, Ok, Cancel];
        if let Purpose::Mask { .. } = self.purpose {
            stops.splice(1..1, [Mode, Folders]);
        }
        match navigate(&stops, &mut self.focus, key) {
            Navigation::Pressed(button) => return Some(button),
            Navigation::Moved => return None,
            Navigation::Other => {}
        }
        if let Purpose::Mask { mode, folders } = &mut self.purpose {
            let clicked = matches!(key.code, KeyCode::Char(c) if clicked_row(c) == Some(2));
            if clicked {
                self.focus = Mode;
            }
            if key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::CONTROL
                || self.focus == Folders && key.code == KeyCode::Char(' ')
            {
                *folders = !*folders;
                return None;
            }
            if self.focus == Mode {
                *mode = match key.code {
                    KeyCode::Left => mode.next().next(),
                    KeyCode::Right | KeyCode::Char(' ') => mode.next(),
                    _ if clicked => mode.next(),
                    _ => *mode,
                };
                self.title = mode.title().into();
            }
        }
        if self.focus == Field {
            self.input.key(key);
        }
        None
    }
}

/// A question of ssh whose answer nobody should see.
pub struct SecretDialog {
    pub title: String,
    pub lines: Vec<String>,
    pub input: TextInput,
    /// Whether to save the answer, if that is possible.
    pub save: Option<bool>,
    pub focus: InputFocus,
}

impl SecretDialog {
    pub fn key(&mut self, key: KeyEvent) -> Option<Pressed> {
        use InputFocus::{Cancel, Field, Ok, Save};
        let mut stops = vec![Field, Ok, Cancel];
        if self.save.is_some() {
            stops.insert(1, Save);
        }
        match navigate(&stops, &mut self.focus, key) {
            Navigation::Pressed(button) => return Some(button),
            Navigation::Moved => return None,
            Navigation::Other => {}
        }
        if key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL
            || self.focus == Save && key.code == KeyCode::Char(' ')
        {
            self.save = self.save.map(|save| !save);
        } else if self.focus == Field {
            self.input.key(key);
        }
        None
    }
}

/// The buttons that show how far an operation is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgressFocus {
    #[default]
    Background,
    Next,
    Cancel,
}

impl ProgressFocus {
    /// The buttons that are shown. Showing a file later, while the user does something else, would
    /// disturb, so unpacking it can't go to the background.
    pub fn buttons(unpacking: bool, jobs: usize) -> &'static [ProgressFocus] {
        use ProgressFocus::{Background, Cancel, Next};
        match (unpacking, jobs) {
            (true, _) => &[Cancel],
            (false, 0 | 1) => &[Background, Cancel],
            (false, _) => &[Background, Next, Cancel],
        }
    }

    /// This one if it is shown, or else the first.
    pub fn among(self, buttons: &[ProgressFocus]) -> ProgressFocus {
        if buttons.contains(&self) { self } else { buttons[0] }
    }

    /// Moves the focus, or returns the button that was pressed.
    pub fn key(&mut self, buttons: &[ProgressFocus], key: KeyEvent) -> Option<ProgressFocus> {
        *self = self.among(buttons);
        let n = buttons.len();
        let at = buttons.iter().position(|b| b == self).unwrap_or(0);
        let pressed = match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => {
                *self = buttons[(at + n - 1) % n];
                return None;
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => {
                *self = buttons[(at + 1) % n];
                return None;
            }
            // A shortcut such as Ctrl+C must not press a button.
            _ if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                return None;
            }
            // Enter often started it, and pressed once too often must not cancel it.
            KeyCode::Enter if buttons.len() == 1 => return None,
            KeyCode::Enter | KeyCode::Char(' ') => *self,
            KeyCode::Esc => buttons[0],
            KeyCode::Char('b' | 'B') => ProgressFocus::Background,
            KeyCode::Char('n' | 'N') => ProgressFocus::Next,
            KeyCode::Char('c' | 'C') => ProgressFocus::Cancel,
            _ => return None,
        };
        buttons.contains(&pressed).then_some(pressed)
    }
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
            KeyCode::Enter | KeyCode::Char(' ') => {
                return Some(self.buttons[self.focus].reply.clone());
            }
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
