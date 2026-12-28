//! Dialog state. Drawing is in `draw`, and what the choices do is in `app`.

use crate::input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use tfm_core::mask::MaskMode;
use tfm_core::ops::{Answer, OpKind};
use tfm_core::panel::SortKey;

pub type JobId = u64;

pub enum Dialog {
    Input(InputDialog),
    Choice(Choice),
    Progress(JobId),
    Help { scroll: u16 },
}

pub struct InputDialog {
    pub title: String,
    pub label: String,
    pub input: TextInput,
    pub purpose: Purpose,
}

pub enum Purpose {
    Transfer {
        kind: OpKind,
        sources: Vec<PathBuf>,
    },
    MakeDir,
    Mask {
        mode: MaskMode,
        folders: bool,
    },
    /// A new name for the destination of a conflict.
    ConflictName(JobId),
    ViewerSearch,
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
    Sort(SortKey),
    /// Show a volume in a panel (0 is the left one).
    Volume(usize, PathBuf),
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

    /// Moves the focus, or returns the chosen button's reply.
    pub fn key(&mut self, key: KeyEvent) -> Option<Reply> {
        let n = self.buttons.len();
        match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => self.focus = (self.focus + n - 1) % n,
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => self.focus = (self.focus + 1) % n,
            KeyCode::Enter => return Some(self.buttons[self.focus].reply.clone()),
            KeyCode::Esc => return Some(Reply::Close),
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
