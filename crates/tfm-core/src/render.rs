//! Rendered views of text files, such as Markdown, for the preview and the viewer.
//!
//! A renderer turns a file into a [`Document`], which doesn't depend on the window. A [`Page`]
//! lays it out for a width. Every row knows its place in the file, to keep that place when
//! switching between source and rendered view.

use crate::highlight::Style;
use crate::viewer::Search;
use crate::{markdown, viewer};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use unicode_width::UnicodeWidthChar;

/// Larger files are only shown as source, because rendering needs the whole file.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub const DIM: Style =
    Style { colour: Some(8), bold: false, italic: false, underline: false, strike: false };

/// Turns text into blocks. Without `colours` it skips the slow part, highlighting code; it may
/// also skip that once `cancelled` is set.
pub type Renderer = fn(text: &str, colours: bool, cancelled: &AtomicBool) -> Vec<Block>;

/// The renderer for a file, if there is one for its type.
pub fn renderer(path: &Path) -> Option<Renderer> {
    let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match extension.as_str() {
        "md" | "markdown" | "mdown" | "mkd" => Some(markdown::blocks),
        _ => None,
    }
}

/// Text in one style. A line feed in it is a line break.
#[derive(Debug, Clone)]
pub struct Span {
    pub text: String,
    pub style: Style,
    /// Where it starts in the source.
    pub offset: usize,
}

/// What stands before the first row of a block, and before the others: indentation, bullets, bars.
#[derive(Debug, Clone, Default)]
pub struct Prefix {
    pub first: String,
    pub rest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug)]
pub struct TableRow {
    pub offset: usize,
    pub cells: Vec<Vec<Span>>,
}

#[derive(Debug)]
pub enum Block {
    /// Wrapped between words, or for code anywhere.
    Text {
        prefix: Prefix,
        offset: usize,
        spans: Vec<Span>,
        code: bool,
    },
    Rule {
        prefix: Prefix,
        offset: usize,
    },
    /// The first row is the header.
    Table {
        prefix: Prefix,
        columns: Vec<Align>,
        rows: Vec<TableRow>,
    },
}

#[derive(Debug)]
pub struct Document {
    blocks: Vec<Block>,
    /// Length of a byte order mark, which the blocks' offsets don't include.
    base: usize,
    /// Where each line of the file starts.
    lines: Vec<u64>,
}

impl Document {
    pub fn new(bytes: &[u8], render: Renderer, colours: bool, cancelled: &AtomicBool) -> Document {
        let base = if bytes.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 };
        // Invalid bytes become one character of one byte each, so that the offsets stay right.
        let mut text = String::with_capacity(bytes.len());
        for chunk in bytes[base..].utf8_chunks() {
            text.push_str(chunk.valid());
            text.extend(chunk.invalid().iter().map(|_| '\x01'));
        }
        let starts = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n');
        let lines = std::iter::once(0).chain(starts.map(|(i, _)| i as u64 + 1)).collect();
        Document { blocks: render(&text, colours, cancelled), base, lines }
    }

    /// The number of the line that contains `offset`, from 0.
    pub fn line_at(&self, offset: u64) -> usize {
        self.lines.partition_point(|&start| start <= offset).saturating_sub(1)
    }

    pub fn line_start(&self, line: usize) -> u64 {
        self.lines[line.min(self.lines.len() - 1)]
    }

    fn layout(&self, width: usize) -> Vec<Row> {
        let mut layout = Layout { rows: Vec::new(), width: width.max(1), base: self.base as u64 };
        for block in &self.blocks {
            match block {
                Block::Text { prefix, offset, spans, code } => {
                    layout.text(prefix, *offset, &glyphs(spans), !code);
                }
                Block::Rule { prefix, offset } => {
                    let room = layout.room(prefix);
                    layout.row(&prefix.first, &dim(&"─".repeat(room)), *offset, None);
                }
                Block::Table { prefix, columns, rows } => layout.table(prefix, columns, rows),
            }
        }
        layout.rows
    }
}

/// One row on screen.
#[derive(Debug, Clone)]
struct Row {
    offset: u64,
    text: String,
    styles: Vec<(usize, Style)>,
    /// Where the text starts after the prefix, as a character position.
    body: usize,
    /// For a row that continues the one above: what the line break replaced.
    joined: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
struct Glyph {
    c: char,
    width: usize,
    style: Style,
    offset: usize,
}

fn glyphs(spans: &[Span]) -> Vec<Glyph> {
    let mut out: Vec<Glyph> = Vec::new();
    for span in spans {
        for (i, c) in span.text.char_indices() {
            let last = out.last().map(|g| (g.c, g.width));
            let width = match (c, last) {
                // Asks for the emoji form of the character before, which is wide.
                ('\u{fe0f}', Some((_, 1))) => 1,
                // Joined to the emoji before.
                (_, Some(('\u{200d}', _))) | ('\u{1f3fb}'..='\u{1f3ff}', Some((_, 2))) => 0,
                _ => c.width().unwrap_or(0),
            };
            out.push(Glyph { c, width, style: span.style, offset: span.offset + i });
        }
    }
    out
}

fn dim(text: &str) -> Vec<Glyph> {
    glyphs(&[Span { text: text.into(), style: DIM, offset: 0 }])
}

fn width_of(text: &[Glyph]) -> usize {
    text.iter().map(|g| g.width).sum()
}

/// Breaks text into rows. With each comes what the break before it replaced, if it isn't a line
/// break of the text itself.
fn wrap(text: &[Glyph], width: usize, words: bool) -> Vec<(&[Glyph], Option<&'static str>)> {
    let mut rows = Vec::new();
    for mut line in text.split(|g| g.c == '\n') {
        let mut joined = None;
        loop {
            let mut used = 0;
            let fits = line.iter().take_while(|g| {
                used += g.width;
                used <= width
            });
            // At least one character, or it would never end.
            let fits = fits.count().max(1);
            if fits >= line.len() {
                rows.push((line, joined));
                break;
            }
            let space = line[..=fits].iter().rposition(|g| g.c == ' ').filter(|&i| words && i > 0);
            if let Some(space) = space {
                rows.push((&line[..space], joined));
                line = &line[space + 1..];
                joined = Some(" ");
            } else {
                rows.push((&line[..fits], joined));
                line = &line[fits..];
                joined = Some("");
            }
        }
    }
    rows
}

struct Layout {
    rows: Vec<Row>,
    width: usize,
    base: u64,
}

impl Layout {
    /// Width left beside a prefix. A very deep one is cut, so that there is always some.
    fn room(&self, prefix: &Prefix) -> usize {
        let used = width_of(&dim(&prefix.first)).max(width_of(&dim(&prefix.rest)));
        (self.width - used.min(self.width / 2)).max(1)
    }

    fn row(&mut self, prefix: &str, text: &[Glyph], offset: usize, joined: Option<&'static str>) {
        let mut row = Row { offset: 0, text: String::new(), styles: Vec::new(), body: 0, joined };
        // Positions are looked up by bisection, so they must never decrease.
        let last = self.rows.last().map_or(0, |r| r.offset);
        row.offset = (self.base + offset as u64).max(last);
        let mut used = 0;
        let prefix = dim(prefix).into_iter().take_while(|g| {
            used += g.width;
            used <= self.width / 2
        });
        let prefix: Vec<Glyph> = prefix.collect();
        row.body = prefix.len();
        let mut style = None;
        for (i, g) in prefix.iter().chain(text).enumerate() {
            if style != Some(g.style) {
                row.styles.push((i, g.style));
                style = Some(g.style);
            }
            row.text.push(g.c);
        }
        self.rows.push(row);
    }

    fn text(&mut self, prefix: &Prefix, offset: usize, text: &[Glyph], words: bool) {
        let room = self.room(prefix);
        for (i, (row, joined)) in wrap(text, room, words).into_iter().enumerate() {
            let before = if i == 0 { &prefix.first } else { &prefix.rest };
            let offset = row.first().map_or(offset, |g| g.offset);
            self.row(before, row, offset, joined);
        }
    }

    fn table(&mut self, prefix: &Prefix, columns: &[Align], rows: &[TableRow]) {
        const SEPARATOR: &str = " │ ";
        const MIN: usize = 4;
        let n = columns.len();
        let cells: Vec<Vec<Vec<Glyph>>> =
            rows.iter().map(|r| r.cells.iter().map(|c| glyphs(c)).collect()).collect();
        let mut widths = vec![1; n];
        for (width, cell) in cells.iter().flat_map(|row| widths_with(row, n)) {
            widths[width] = widths[width].max(cell);
        }
        let room = self.room(prefix).saturating_sub(3 * n.saturating_sub(1));
        if widths.iter().sum::<usize>() > room {
            if room < n * MIN {
                return self.records(prefix, rows, &cells);
            }
            // Narrow columns keep their width; the others share the rest.
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by_key(|&i| widths[i]);
            let mut left = room;
            for (done, i) in order.into_iter().enumerate() {
                widths[i] = widths[i].min(left / (n - done));
                left -= widths[i];
            }
        }
        let separator = dim(SEPARATOR);
        for (r, row) in cells.iter().enumerate() {
            let wrapped: Vec<Vec<&[Glyph]>> = (0..n)
                .map(|i| {
                    let cell = row.get(i).map_or(&[][..], |c| c);
                    wrap(cell, widths[i], true).into_iter().map(|(line, _)| line).collect()
                })
                .collect();
            for y in 0..wrapped.iter().map(Vec::len).max().unwrap_or(0) {
                let mut line = Vec::new();
                for (i, cell) in wrapped.iter().enumerate() {
                    if i > 0 {
                        line.extend(&separator);
                    }
                    let text = cell.get(y).copied().unwrap_or_default();
                    let space = widths[i].saturating_sub(width_of(text));
                    let before = match columns[i] {
                        Align::Left => 0,
                        Align::Center => space / 2,
                        Align::Right => space,
                    };
                    let blank = Glyph { c: ' ', width: 1, style: Style::default(), offset: 0 };
                    line.extend(std::iter::repeat_n(blank, before));
                    line.extend(text);
                    line.extend(std::iter::repeat_n(blank, space - before));
                }
                let before = if r == 0 && y == 0 { &prefix.first } else { &prefix.rest };
                self.row(before, &line, rows[r].offset, None);
            }
            if r == 0 {
                let parts: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
                self.row(&prefix.rest, &dim(&parts.join("─┼─")), rows[r].offset, None);
            }
        }
    }

    /// A table with too many columns for the width: every cell on a line of its own, after the
    /// name of its column.
    fn records(&mut self, prefix: &Prefix, rows: &[TableRow], cells: &[Vec<Vec<Glyph>>]) {
        let rest = Prefix { first: prefix.rest.clone(), rest: prefix.rest.clone() };
        let mut before = prefix;
        // Only a header: show at least that.
        let skip = usize::from(rows.len() > 1);
        for (r, row) in cells.iter().enumerate().skip(skip) {
            if r > skip {
                self.row(prefix.rest.trim_end(), &[], rows[r].offset, None);
            }
            for (i, cell) in row.iter().enumerate() {
                let mut line = Vec::new();
                if skip > 0 {
                    line.extend(cells[0].get(i).into_iter().flatten());
                    line.extend(dim(": "));
                }
                line.extend(cell);
                for g in &mut line {
                    g.offset = rows[r].offset;
                }
                self.text(before, rows[r].offset, &line, true);
                before = &rest;
            }
        }
    }
}

/// The columns of a table row with the width each one needs.
fn widths_with(row: &[Vec<Glyph>], n: usize) -> impl Iterator<Item = (usize, usize)> {
    row.iter()
        .take(n)
        .enumerate()
        .map(|(i, cell)| (i, cell.split(|g| g.c == '\n').map(width_of).max().unwrap_or(0)))
}

/// A document laid out for a window, and what of it is on screen.
#[derive(Default)]
pub struct Page {
    /// First visible row; [`Page::update`] keeps it from going past the end.
    pub top: usize,
    document: Option<Arc<Document>>,
    width: usize,
    rows: Vec<Row>,
    /// A place in the file to show at the next update.
    target: Option<u64>,
    /// The last search match: its characters in each row.
    found: Vec<(usize, usize, usize)>,
}

impl Page {
    /// Prepares for drawing. The place in the file stays when the width or the document changed.
    pub fn update(&mut self, document: &Arc<Document>, width: usize, height: usize) {
        let same = self.document.as_ref().is_some_and(|d| Arc::ptr_eq(d, document));
        if !same || self.width != width {
            let target = self.target.take().unwrap_or(self.offset());
            let before = (self.width, self.rows.len());
            self.rows = document.layout(width);
            self.width = width;
            self.document = Some(document.clone());
            // Colours arriving later don't move anything.
            if before != (width, self.rows.len()) {
                self.found.clear();
            }
            self.top = self.row_at(target);
        } else if let Some(target) = self.target.take() {
            self.top = self.row_at(target);
        }
        self.top = self.top.min(self.rows.len().saturating_sub(height));
    }

    /// The first row for a place in the file.
    fn row_at(&self, offset: u64) -> usize {
        let after = self.rows.partition_point(|r| r.offset <= offset);
        let Some(row) = after.checked_sub(1).map(|i| &self.rows[i]) else { return 0 };
        self.rows.partition_point(|r| r.offset < row.offset)
    }

    /// The place in the file of the first visible row.
    pub fn offset(&self) -> u64 {
        match (self.target, self.top.min(self.rows.len().saturating_sub(1))) {
            (Some(target), _) => target,
            (None, 0) => 0,
            (None, top) => self.rows[top].offset,
        }
    }

    pub fn go_to(&mut self, offset: u64) {
        self.target = Some(offset);
        self.found.clear();
    }

    pub fn scroll(&mut self, rows: isize) {
        self.top = self.top.saturating_add_signed(rows);
    }

    pub fn visible(&self, height: usize) -> Vec<viewer::Row> {
        let rows = self.rows.iter().enumerate().skip(self.top).take(height);
        rows.map(|(i, r)| viewer::Row {
            offset: r.offset,
            text: r.text.clone(),
            highlight: self.found.iter().find(|f| f.0 == i).map(|f| (f.1, f.2)),
            styles: r.styles.clone(),
        })
        .collect()
    }

    /// Finds the next match after the last one, or from the first visible row, ignoring ASCII case;
    /// or the previous one before that place. Continues from the other end. Text is found also
    /// where it is broken between rows.
    pub fn search(&mut self, text: &str, backwards: bool) -> Search {
        let needle: Vec<char> = text.to_ascii_lowercase().chars().collect();
        if needle.is_empty() {
            return Search::NotFound;
        }
        let from = match self.found.first() {
            Some(f) if backwards => (f.0, f.1),
            Some(f) => (f.0, f.1 + 1),
            None => (self.top, 0),
        };
        // The match to go to, and the one to continue with from the other end.
        let mut hit: Option<Vec<(char, usize, usize)>> = None;
        let mut other = None;
        let mut row = 0;
        while row < self.rows.len() && (hit.is_none() || backwards && row <= from.0) {
            // One line of text, with the place of each character.
            let mut line: Vec<(char, usize, usize)> = Vec::new();
            loop {
                let r = &self.rows[row];
                let gap = if line.is_empty() { "" } else { r.joined.unwrap_or_default() };
                line.extend(gap.chars().map(|c| (c, row, r.body)));
                let body = r.text.chars().enumerate().skip(r.body);
                line.extend(body.map(|(i, c)| (c.to_ascii_lowercase(), row, i)));
                row += 1;
                if self.rows.get(row).is_none_or(|r| r.joined.is_none()) {
                    break;
                }
            }
            for w in line.windows(needle.len()) {
                if !w.iter().map(|p| p.0).eq(needle.iter().copied()) {
                    continue;
                }
                let wanted = ((w[0].1, w[0].2) < from) == backwards;
                let place = if wanted { &mut hit } else { &mut other };
                // Backwards, the last one counts.
                if backwards || place.is_none() {
                    *place = Some(w.to_vec());
                }
            }
        }
        let result = if hit.is_some() { Search::Found } else { Search::Continued };
        let Some(hit) = hit.or(other) else { return Search::NotFound };
        self.found.clear();
        for (_, row, i) in hit {
            match self.found.last_mut() {
                Some(f) if f.0 == row => f.2 = i + 1,
                _ => self.found.push((row, i, i + 1)),
            }
        }
        self.top = self.found[0].0;
        result
    }

    pub fn forget_match(&mut self) {
        self.found.clear();
    }
}

/// Renders a file for the viewer, on a thread of its own. Dropping it stops the work.
pub struct Rendering {
    state: Arc<Mutex<(Option<Arc<Document>>, bool)>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Rendering {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Rendering {
    pub fn start(path: PathBuf, render: Renderer) -> Rendering {
        let state = Arc::new(Mutex::new((None, false)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = (state.clone(), cancelled.clone());
        thread::spawn(move || {
            let (state, cancelled) = worker;
            let mut bytes = Vec::new();
            let read = File::open(path).and_then(|f| f.take(MAX_BYTES).read_to_end(&mut bytes));
            // If the file can't be read, there is only the source view, which says why.
            if read.is_ok() {
                // Highlighting code takes a moment, so show the text first.
                for colours in [false, true] {
                    if !cancelled.load(Ordering::Relaxed) {
                        let document = Document::new(&bytes, render, colours, &cancelled);
                        lock(&state).0 = Some(Arc::new(document));
                    }
                }
            }
            lock(&state).1 = true;
        });
        Rendering { state, cancelled }
    }

    pub fn document(&self) -> Option<Arc<Document>> {
        lock(&self.state).0.clone()
    }

    pub fn is_done(&self) -> bool {
        lock(&self.state).1
    }
}

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(source: &[u8], width: usize) -> Page {
        let render = renderer(Path::new("a.MD")).unwrap();
        let document = Document::new(source, render, true, &AtomicBool::new(false));
        let mut page = Page::default();
        page.update(&Arc::new(document), width, 1);
        page
    }

    fn rows(source: &str, width: usize) -> Vec<String> {
        let rows = page(source.as_bytes(), width).visible(1000);
        rows.into_iter().map(|r| r.text.trim_end().to_string()).collect()
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(
            rows("one two\nthree abcdefghijk\n", 9),
            ["one two", "three", "abcdefghi", "jk"]
        );
        assert_eq!(rows("ab  \ncd\n", 9), ["ab", "cd"]);
        assert_eq!(rows("日本語日本\n", 5), ["日本", "語日", "本"]);
    }

    #[test]
    fn lists_quotes_and_code() {
        let source = "# Title\nText\n\n- one two\n  - [x] in\n- \n\n3. a\n4. b\n\n> q r\n>\n> s\n\n```rust\nfn  a() {}\n\n\tb\n```\n";
        let expected = [
            "Title", "", "Text", "", "• one", "  two", "  ☑ in", "•", "", "3. a", "4. b", "",
            "│ q r", "│", "│ s", "", "  fn  a(", "  ) {}", "", "      b",
        ];
        assert_eq!(rows(source, 8), expected);
    }

    #[test]
    fn tables_fit_the_width() {
        let source = "|a|long name|\n|-|-:|\n|1|x y z|\n|⚠️|r|\n";
        assert_eq!(
            rows(source, 80),
            ["a  │ long name", "───┼──────────", "1  │     x y z", "⚠️ │         r"]
        );
        assert_eq!(rows(source, 11)[..3], ["a  │   long", "   │   name", "───┼───────"]);
        assert_eq!(rows(source, 9)[..3], ["a: 1", "long", "name: x y"]);
    }

    #[test]
    fn links_pictures_html_and_front_matter() {
        assert_eq!(
            rows("---\nt: 1\n---\n[a](http://b) ![p](c.png) ![](d/e.png) x&amp;y<br>z\n", 60),
            ["  t: 1", "", "a [Picture: p] [Picture: e.png] x&y", "z"]
        );
        let html = "<!-- no\n -->\n<p align=\"center\">\n  <img src=\"a\" alt=\"Logo\">\n  <b>Hi</b> &lt;you&gt;\n</p>\n";
        assert_eq!(rows(html, 60), ["[Picture: Logo] Hi <you>"]);
    }

    #[test]
    fn unsafe_and_odd_input_is_harmless() {
        assert_eq!(rows("a\x1b[2Jb\n", 60), ["a·[2Jb"]);
        assert!(rows("", 10).is_empty());
        let deep = format!("{}deep text\n", "> ".repeat(500));
        for width in [0, 1, 2, 3, 20] {
            assert!(!rows(&deep, width).is_empty());
            assert!(!rows("|a|b|\n|-|-|\n|1|2|\n\n***\n\n- 日\n", width).is_empty());
        }
    }

    #[test]
    fn keeps_the_place() {
        let mut source = b"\xef\xbb\xbf# T\n\n\xff\xff ".to_vec();
        source.extend("word ".repeat(100).bytes());
        source.extend(b"\n\n## Here\n\ntext\n");
        source.extend("\nmore\n".repeat(50).bytes());
        let mut p = page(&source, 20);
        let here = source.windows(4).position(|w| w == b"Here").unwrap() as u64;
        assert_eq!(p.rows[0].text, "T");
        p.go_to(here);
        let document = p.document.clone().unwrap();
        for width in [20, 50, 10] {
            p.update(&document, width, 5);
            assert_eq!((p.visible(1)[0].text.as_str(), p.offset()), ("Here", here));
        }
        assert_eq!(document.line_at(here), 4);
        assert_eq!(document.line_start(4), here - 3);
    }

    #[test]
    fn search_crosses_row_breaks() {
        let mut p = page(b"one Two three\n\n- two **th**ree\n", 8);
        let (first, second) = ([(0, 4, 7), (1, 0, 2)], [(3, 2, 5), (4, 2, 4)]);
        for (backwards, result, found) in [
            (false, Search::Found, first),
            (false, Search::Found, second),
            (false, Search::Continued, first),
            (true, Search::Continued, second),
            (true, Search::Found, first),
        ] {
            assert_eq!(p.search("two th", backwards), result);
            assert_eq!((&p.found[..], p.top), (&found[..], found[0].0));
        }
        assert_eq!(p.search("four", true), Search::NotFound);
        // Several in one line.
        p.forget_match();
        p.top = 1;
        for (backwards, found) in [(true, (0, 6, 7)), (true, (0, 0, 1)), (false, (0, 6, 7))] {
            assert_eq!(p.search("o", backwards), Search::Found);
            assert_eq!(p.found, [found]);
        }
    }

    #[test]
    fn code_has_colours() {
        let rows = page(b"```rust\nfn a() {}\n```\n", 40).visible(1);
        assert!(rows[0].styles.iter().any(|(_, s)| s.colour.is_some_and(|c| c != 8)));
    }
}
