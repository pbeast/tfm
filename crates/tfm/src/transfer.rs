//! The dialog for copying and moving, also into a new ZIP file.

use crate::input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use tfm_core::files::is_zip_name;
use tfm_core::ops::OpKind;
use tfm_core::pack::{Encryption, Protection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferFocus {
    Target,
    Zip,
    Password,
    Repeat,
    Encryption,
}

pub struct TransferDialog {
    pub kind: OpKind,
    pub sources: Vec<PathBuf>,
    /// What is copied where, above the target.
    pub label: String,
    pub target: TextInput,
    /// Whether to create a ZIP file.
    pub zip: bool,
    pub password: TextInput,
    pub repeat: TextInput,
    pub encryption: Encryption,
    pub focus: TransferFocus,
    /// Why it can't start.
    pub problem: Option<String>,
}

pub enum TransferAction {
    Start,
    Cancel,
}

impl TransferDialog {
    pub fn new(kind: OpKind, sources: Vec<PathBuf>, label: String, target: &str) -> Self {
        TransferDialog {
            kind,
            sources,
            label,
            target: TextInput::prefilled(target),
            zip: false,
            password: TextInput::default(),
            repeat: TextInput::default(),
            encryption: Encryption::default(),
            focus: TransferFocus::Target,
            problem: None,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.kind == OpKind::Copy { "Copy" } else { "Move or rename" }
    }

    /// Whether the encryption matters, so that it is shown.
    pub fn encrypts(&self) -> bool {
        self.zip && !self.password.is_empty()
    }

    pub fn protection(&self) -> Option<Protection> {
        let password = self.password.text().to_string();
        self.encrypts().then_some(Protection { method: self.encryption, password })
    }

    /// The fields that are shown, in order.
    fn fields(&self) -> Vec<TransferFocus> {
        use TransferFocus::{Encryption, Password, Repeat, Target, Zip};
        let mut fields = vec![Target, Zip];
        if self.zip {
            fields.extend([Password, Repeat]);
        }
        if self.encrypts() {
            fields.push(Encryption);
        }
        fields
    }

    fn move_focus(&mut self, back: bool) {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.focus).unwrap_or(0);
        let step = if back { fields.len() - 1 } else { 1 };
        self.focus = fields[(at + step) % fields.len()];
    }

    fn toggle_zip(&mut self) {
        self.zip = !self.zip;
        if !self.fields().contains(&self.focus) {
            self.focus = TransferFocus::Zip;
        }
    }

    fn toggle_encryption(&mut self) {
        if self.encrypts() {
            self.encryption = match self.encryption {
                Encryption::Aes256 => Encryption::Legacy,
                Encryption::Legacy => Encryption::Aes256,
            };
        }
    }

    /// The text field that has the focus.
    pub fn input(&mut self) -> Option<&mut TextInput> {
        match self.focus {
            TransferFocus::Target => Some(&mut self.target),
            TransferFocus::Password => Some(&mut self.password),
            TransferFocus::Repeat => Some(&mut self.repeat),
            TransferFocus::Zip | TransferFocus::Encryption => None,
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<TransferAction> {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return Some(TransferAction::Cancel),
            KeyCode::Enter if self.zip && self.password.text() != self.repeat.text() => {
                self.problem = Some("The passwords are different.".into());
            }
            KeyCode::Enter => return Some(TransferAction::Start),
            KeyCode::Tab | KeyCode::Down => self.move_focus(false),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(true),
            KeyCode::Char('t') if key.modifiers == KeyModifiers::CONTROL => self.toggle_zip(),
            KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                self.toggle_encryption();
            }
            _ => match (self.focus, key.code) {
                (TransferFocus::Zip, KeyCode::Char(' ')) => self.toggle_zip(),
                (
                    TransferFocus::Encryption,
                    KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right,
                ) => self.toggle_encryption(),
                _ => {
                    if let Some(input) = self.input() {
                        input.key(key);
                    }
                }
            },
        }
        None
    }
}

/// The ZIP file to create for a typed destination: that one, or `Archive.zip` in that folder.
pub fn zip_path(text: &str, path: PathBuf) -> PathBuf {
    let folder = text.ends_with(std::path::is_separator) || path.is_dir();
    if is_zip_name(&path) && !folder { path } else { path.join("Archive.zip") }
}
