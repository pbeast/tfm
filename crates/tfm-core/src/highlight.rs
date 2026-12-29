//! Syntax highlighting, for the preview and the viewer.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::theme::EmbeddedThemeName;

/// Longer lines are usually generated, and slow to highlight.
const MAX_LINE: usize = 1000;
/// How much of a file the viewer highlights. A line's colours depend on everything before it, so
/// this has to start at the top, and takes about a second per megabyte.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
const REPORT_INTERVAL: Duration = Duration::from_millis(30);

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
/// Uses the terminal's own colours, so it fits light and dark ones.
static THEME: LazyLock<Theme> =
    LazyLock::new(|| two_face::theme::extra().get(EmbeddedThemeName::Ansi).clone());

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    /// A colour of the terminal's palette; `None` is its normal text colour.
    pub colour: Option<u8>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

impl From<syntect::highlighting::Style> for Style {
    fn from(style: syntect::highlighting::Style) -> Style {
        let has = |f| style.font_style.contains(f);
        Style {
            // In this theme an alpha of 0 means that "red" is the number of a palette colour.
            colour: (style.foreground.a == 0).then_some(style.foreground.r),
            bold: has(FontStyle::BOLD),
            italic: has(FontStyle::ITALIC),
            underline: has(FontStyle::UNDERLINE),
            strike: false,
        }
    }
}

/// Highlights the lines of one file, from the first one on.
pub struct Highlighter {
    syntax: &'static SyntaxReference,
    lines: HighlightLines<'static>,
}

impl Highlighter {
    /// Recognizes the language by the file's name or else its first line.
    pub fn new(path: &Path, first_line: &str) -> Highlighter {
        let part =
            |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
        // The whole name first, for files such as "Makefile".
        let syntax = SYNTAXES
            .find_syntax_by_extension(&part(path.file_name()))
            .or_else(|| SYNTAXES.find_syntax_by_extension(&part(path.extension())))
            .or_else(|| SYNTAXES.find_syntax_by_first_line(first_line))
            .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
        Highlighter { syntax, lines: HighlightLines::new(syntax, &THEME) }
    }

    /// For a language by its name or usual file extension, as in Markdown.
    pub fn for_language(name: &str) -> Option<Highlighter> {
        let syntax = SYNTAXES.find_syntax_by_token(name)?;
        Some(Highlighter { syntax, lines: HighlightLines::new(syntax, &THEME) })
    }

    pub fn language(&self) -> &'static str {
        &self.syntax.name
    }

    pub fn is_plain(&self) -> bool {
        self.syntax.name == SYNTAXES.find_syntax_plain_text().name
    }

    /// Splits a line, given with its line end, into pieces of one style.
    pub fn line<'a>(&mut self, line: &'a str) -> Vec<(Style, &'a str)> {
        let pieces = match line.len() {
            0..=MAX_LINE => self.lines.highlight_line(line, &SYNTAXES).ok(),
            _ => None,
        };
        match pieces {
            Some(pieces) => pieces.into_iter().map(|(s, text)| (s.into(), text)).collect(),
            None => vec![(Style::default(), line)],
        }
    }
}

#[derive(Default)]
pub struct Found {
    /// Where each style starts, by offset in the file.
    changes: Vec<(u64, Style)>,
    /// Everything before this offset is highlighted.
    reached: u64,
    done: bool,
}

impl Found {
    /// The style at `offset`. `hint` speeds up asking for increasing offsets; start with 0.
    pub fn style_at(&self, offset: u64, hint: &mut usize) -> Style {
        if offset >= self.reached {
            return Style::default();
        }
        if *hint == 0 {
            *hint = self.changes.partition_point(|&(start, _)| start <= offset);
        }
        while self.changes.get(*hint).is_some_and(|&(start, _)| start <= offset) {
            *hint += 1;
        }
        hint.checked_sub(1).map_or(Style::default(), |i| self.changes[i].1)
    }
}

/// The highlighting of a whole file, which becomes known little by little. Dropping it stops
/// the work.
pub struct Highlights {
    found: Arc<Mutex<Found>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Highlights {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Highlights {
    pub fn start(path: PathBuf) -> Highlights {
        let found = Arc::new(Mutex::new(Found::default()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = (found.clone(), cancelled.clone());
        thread::spawn(move || {
            let (found, cancelled) = worker;
            // If the file can't be read, it just stays without colours.
            let _ = highlight_file(&path, &found, &cancelled);
            lock(&found).done = true;
        });
        Highlights { found, cancelled }
    }

    pub fn is_done(&self) -> bool {
        self.found().done
    }

    pub fn found(&self) -> MutexGuard<'_, Found> {
        lock(&self.found)
    }
}

fn lock(found: &Mutex<Found>) -> MutexGuard<'_, Found> {
    found.lock().unwrap_or_else(PoisonError::into_inner)
}

fn highlight_file(
    path: &Path,
    found: &Mutex<Found>,
    cancelled: &AtomicBool,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(File::open(path)?.take(MAX_BYTES));
    let mut highlighter: Option<Highlighter> = None;
    let mut line = Vec::new();
    let mut offset = 0;
    let mut style = Style::default();
    let mut changes = Vec::new();
    let mut last_report = Instant::now();
    loop {
        line.clear();
        let length = reader.read_until(b'\n', &mut line)? as u64;
        let end = length == 0;
        if end || last_report.elapsed() > REPORT_INTERVAL {
            let mut found = lock(found);
            found.changes.append(&mut changes);
            found.reached = offset;
            last_report = Instant::now();
        }
        if end || cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The offsets have to stay right, so a line that isn't UTF-8 gets no colours.
        let text = std::str::from_utf8(&line).unwrap_or_default();
        let (mark, text) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (3, rest),
            None => (0, text),
        };
        let highlighter = highlighter.get_or_insert_with(|| Highlighter::new(path, text));
        if highlighter.is_plain() {
            return Ok(());
        }
        let mut start = offset + mark;
        let mut add = |start: u64, new: Style| {
            if new != style {
                changes.push((start, new));
                style = new;
            }
        };
        if text.is_empty() {
            add(offset, Style::default());
        }
        for (new, piece) in highlighter.line(text) {
            add(start, new);
            start += piece.len() as u64;
        }
        offset += length;
    }
}
