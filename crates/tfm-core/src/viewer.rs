//! The file viewer's model. It reads only the part of the file that is on screen, so size
//! doesn't matter.

use crate::highlight::{Found, Highlights, Style};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const BLOCK: u64 = 64 * 1024;
/// Longer lines are broken, so that a file without line ends stays usable.
const MAX_LINE: u64 = 16 * 1024;
const TAB: usize = 8;
pub const HEX_BYTES: u64 = 16;
const SEARCH_BLOCK: u64 = 4 * 1024 * 1024;

/// How a search ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    Found,
    /// Found after continuing from the other end of the file.
    Continued,
    NotFound,
    Stopped,
}

pub struct Viewer {
    file: File,
    size: u64,
    block: Vec<u8>,
    block_start: u64,
    pub hex: bool,
    pub wrap: bool,
    /// Offset of the first row on screen.
    top: u64,
    /// First column on screen when not wrapping.
    pub left: usize,
    /// The last search match: offset and length.
    pub found: Option<(u64, u64)>,
    /// `None` for files that aren't text.
    highlights: Option<Highlights>,
}

/// One row on screen.
pub struct Row {
    pub offset: u64,
    pub text: String,
    /// Character range of the search match in `text`.
    pub highlight: Option<(usize, usize)>,
    /// Where each style of the syntax highlighting starts, as a character position.
    pub styles: Vec<(usize, Style)>,
}

impl Viewer {
    pub fn open(path: &Path) -> io::Result<Viewer> {
        // Opening a pipe would wait forever.
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Only files can be viewed."));
        }
        let mut file = File::open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        let mut viewer = Viewer {
            file,
            size,
            block: Vec::new(),
            block_start: 0,
            hex: false,
            wrap: true,
            top: 0,
            left: 0,
            found: None,
            highlights: None,
        };
        viewer.load(0)?;
        viewer.hex = viewer.block.iter().take(8192).any(|&b| b == 0);
        viewer.highlights = (!viewer.hex).then(|| Highlights::start(path.to_path_buf()));
        Ok(viewer)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether more colours may appear.
    pub fn is_highlighting(&self) -> bool {
        self.highlights.as_ref().is_some_and(|h| !h.is_done())
    }

    pub fn top(&self) -> u64 {
        self.top
    }

    fn load(&mut self, offset: u64) -> io::Result<()> {
        let start = offset / BLOCK * BLOCK;
        self.file.seek(SeekFrom::Start(start))?;
        let mut block = Vec::new();
        // Two blocks, so that rows crossing a boundary don't reload back and forth.
        (&self.file).take(2 * BLOCK).read_to_end(&mut block)?;
        self.block = block;
        self.block_start = start;
        Ok(())
    }

    fn byte(&mut self, offset: u64) -> Option<u8> {
        if offset >= self.size {
            return None;
        }
        let cached = |v: &Self| {
            let i = offset.checked_sub(v.block_start)?;
            v.block.get(i as usize).copied()
        };
        cached(self).or_else(|| {
            self.load(offset).ok()?;
            cached(self)
        })
    }

    fn slice(&mut self, start: u64, end: u64) -> Vec<u8> {
        (start..end).map_while(|o| self.byte(o)).collect()
    }

    /// Decodes the character at `offset`: the character and its length in bytes.
    fn char_at(&mut self, offset: u64) -> Option<(char, u64)> {
        let first = self.byte(offset)?;
        let len = match first {
            0..0x80 => return Some((first as char, 1)),
            0xc2..0xe0 => 2,
            0xe0..0xf0 => 3,
            0xf0..0xf5 => 4,
            _ => return Some(('\u{fffd}', 1)),
        };
        let bytes = self.slice(offset, offset + len);
        match std::str::from_utf8(&bytes).ok().and_then(|s| s.chars().next()) {
            Some(c) => Some((c, len)),
            None => Some(('\u{fffd}', 1)),
        }
    }

    /// Lays out one text row. Returns its text, the start of the next row, and the highlight.
    fn text_row(&mut self, start: u64, width: usize) -> (String, u64, Option<(usize, usize)>) {
        let mut text = String::new();
        let (mut offset, mut column, mut count) = (start, 0, 0);
        let mut mark: Option<(usize, usize)> = None;
        while let Some((c, len)) = self.char_at(offset) {
            if c == '\n' {
                offset += 1;
                break;
            }
            let w = char_width(c, column);
            let too_wide = self.wrap && column + w > width && column > 0;
            if too_wide || offset - start >= MAX_LINE {
                break;
            }
            let before = count;
            match c {
                '\r' => {}
                '\t' => {
                    text.extend(std::iter::repeat_n(' ', w));
                    count += w;
                }
                c => {
                    text.push(if c.is_control() { '\u{b7}' } else { c });
                    count += 1;
                }
            }
            if let Some((f, n)) = self.found
                && offset < f + n
                && offset + len > f
            {
                mark = Some((mark.map_or(before, |m| m.0), count));
            }
            column += w;
            offset += len;
        }
        (text, offset, mark)
    }

    fn hex_row(&mut self, start: u64) -> Row {
        let bytes = self.slice(start, start + HEX_BYTES);
        let mut text = format!("{start:010X}  ");
        for i in 0..HEX_BYTES as usize {
            match bytes.get(i) {
                Some(b) => text.push_str(&format!("{b:02X} ")),
                None => text.push_str("   "),
            }
            if i == 7 {
                text.push(' ');
            }
        }
        text.push(' ');
        text.extend(bytes.iter().map(|&b| match b {
            0x20..0x7f => b as char,
            _ => '\u{b7}',
        }));
        let highlight = self.found.and_then(|(f, n)| {
            let from = f.max(start);
            let to = (f + n).min(start + HEX_BYTES);
            let column = |i: u64| 12 + i as usize * 3 + usize::from(i > 7);
            (from < to).then(|| (column(from - start), column(to - start - 1) + 2))
        });
        Row { offset: start, text, highlight, styles: Vec::new() }
    }

    /// The styles of a text row from `start` to `end`.
    fn styles(&mut self, start: u64, end: u64, found: &Found) -> Vec<(usize, Style)> {
        let mut styles = Vec::new();
        let (mut offset, mut column, mut count) = (start, 0, 0);
        let (mut last, mut hint) = (Style::default(), 0);
        while offset < end
            && let Some((c, len)) = self.char_at(offset)
        {
            let style = found.style_at(offset, &mut hint);
            if style != last {
                styles.push((count, style));
                last = style;
            }
            let w = char_width(c, column);
            count += match c {
                '\r' | '\n' => 0,
                '\t' => w,
                _ => 1,
            };
            column += w;
            offset += len;
        }
        styles
    }

    pub fn rows(&mut self, width: usize, height: usize) -> Vec<Row> {
        let highlights = self.highlights.take();
        let found = highlights.as_ref().map(Highlights::found);
        let mut rows = Vec::new();
        let mut offset = self.top;
        while rows.len() < height && offset < self.size {
            if self.hex {
                rows.push(self.hex_row(offset));
                offset += HEX_BYTES;
            } else {
                let (text, next, highlight) = self.text_row(offset, width);
                let styles = found.as_ref().map(|f| self.styles(offset, next, f));
                rows.push(Row { offset, text, highlight, styles: styles.unwrap_or_default() });
                offset = next.max(offset + 1);
            }
        }
        drop(found);
        self.highlights = highlights;
        rows
    }

    /// Start of the line containing `offset`, looking back at most [`MAX_LINE`].
    fn line_start(&mut self, offset: u64) -> u64 {
        let limit = offset.saturating_sub(MAX_LINE);
        let mut o = offset;
        while o > limit {
            if self.byte(o - 1) == Some(b'\n') {
                return o;
            }
            o -= 1;
        }
        // In the middle of a very long line: don't start inside a character.
        while o < offset && self.byte(o).is_some_and(|b| b & 0xc0 == 0x80) {
            o += 1;
        }
        o
    }

    fn previous_row(&mut self, offset: u64, width: usize) -> u64 {
        if offset == 0 {
            return 0;
        }
        let mut row = self.line_start(offset - 1);
        loop {
            let next = self.text_row(row, width).1.max(row + 1);
            if next >= offset {
                return row;
            }
            row = next;
        }
    }

    pub fn scroll(&mut self, rows: isize, width: usize, height: usize) {
        if self.hex {
            let delta = rows as i64 * HEX_BYTES as i64;
            self.top = self.top.saturating_add_signed(delta).min(self.last_top(width, height));
            return;
        }
        for _ in 0..rows.unsigned_abs() {
            if rows < 0 {
                self.top = self.previous_row(self.top, width);
            } else {
                if self.top >= self.last_top(width, height) {
                    break;
                }
                self.top = self.text_row(self.top, width).1;
            }
        }
    }

    /// The top offset that shows the end of the file at the bottom of the screen.
    fn last_top(&mut self, width: usize, height: usize) -> u64 {
        if self.hex {
            let rows = self.size.div_ceil(HEX_BYTES);
            return rows.saturating_sub(height as u64) * HEX_BYTES;
        }
        let mut top = self.size;
        for _ in 0..height {
            top = self.previous_row(top, width);
        }
        top
    }

    pub fn to_start(&mut self) {
        self.top = 0;
        self.left = 0;
    }

    pub fn to_end(&mut self, width: usize, height: usize) {
        self.top = self.last_top(width, height);
    }

    /// Shows the row that contains `offset` at the top.
    pub fn go_to(&mut self, offset: u64, width: usize, height: usize) {
        let row = if self.hex {
            offset / HEX_BYTES * HEX_BYTES
        } else {
            self.previous_row((offset + 1).min(self.size), width)
        };
        self.top = row.min(self.last_top(width, height));
        self.left = 0;
    }

    pub fn toggle_hex(&mut self) {
        self.hex = !self.hex;
        self.left = 0;
        self.realign();
    }

    pub fn toggle_wrap(&mut self) {
        self.wrap = !self.wrap;
        self.left = 0;
        self.realign();
    }

    fn realign(&mut self) {
        self.top =
            if self.hex { self.top / HEX_BYTES * HEX_BYTES } else { self.line_start(self.top) };
    }

    /// Finds the next match after the last one, or from the top of the screen, ignoring ASCII case;
    /// or the previous one before that place. Continues from the other end of the file.
    /// `keep_going` is called between blocks; returning false stops.
    pub fn search(
        &mut self,
        text: &str,
        width: usize,
        backwards: bool,
        mut keep_going: impl FnMut() -> bool,
    ) -> io::Result<Search> {
        let needle = text.as_bytes().to_ascii_lowercase();
        if needle.is_empty() {
            return Ok(Search::NotFound);
        }
        let from = match self.found {
            Some((found, _)) if backwards => found,
            Some((found, _)) => found + 1,
            None => self.top,
        };
        let (before, after) = ((0, from), (from, self.size));
        let parts = if backwards { [before, after] } else { [after, before] };
        let mut scanned = 0;
        for (part, result) in parts.into_iter().zip([Search::Found, Search::Continued]) {
            // The matches that start in this part.
            let (mut start, mut end) = part;
            while start < end {
                if scanned >= SEARCH_BLOCK && !keep_going() {
                    return Ok(Search::Stopped);
                }
                let len = SEARCH_BLOCK.min(end - start);
                let block = if backwards { end - len } else { start };
                if let Some(offset) = self.find_in_block(&needle, block, len, backwards)? {
                    self.found = Some((offset, needle.len() as u64));
                    self.top = if self.hex {
                        offset / HEX_BYTES * HEX_BYTES
                    } else {
                        // The row containing the match, not just its line.
                        self.previous_row(offset + 1, width)
                    };
                    return Ok(result);
                }
                scanned += len;
                if backwards {
                    end = block;
                } else {
                    start += len;
                }
            }
        }
        Ok(Search::NotFound)
    }

    /// The first or last match that starts in the `len` bytes from `start`.
    fn find_in_block(
        &mut self,
        needle: &[u8],
        start: u64,
        len: u64,
        last: bool,
    ) -> io::Result<Option<u64>> {
        let mut buffer = Vec::new();
        self.file.seek(SeekFrom::Start(start))?;
        (&self.file).take(len + needle.len() as u64 - 1).read_to_end(&mut buffer)?;
        buffer.make_ascii_lowercase();
        let hit = |w: &[u8]| w[0] == needle[0] && w == needle;
        let mut windows = buffer.windows(needle.len());
        let i = if last { windows.rposition(hit) } else { windows.position(hit) };
        Ok(i.map(|i| start + i as u64))
    }
}

fn char_width(c: char, column: usize) -> usize {
    match c {
        '\r' => 0,
        '\t' => TAB - column % TAB,
        c if c.is_control() => 1,
        c => unicode_width(c),
    }
}

/// A rough column width: wide East Asian characters and emoji take two columns.
fn unicode_width(c: char) -> usize {
    match c as u32 {
        0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(data: &[u8]) -> (tempfile::TempDir, Viewer) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, data).unwrap();
        let v = Viewer::open(&path).unwrap();
        (dir, v)
    }

    fn texts(v: &mut Viewer, w: usize, h: usize) -> Vec<String> {
        v.rows(w, h).into_iter().map(|r| r.text).collect()
    }

    #[test]
    fn wraps_and_scrolls_both_ways() {
        let (_d, mut v) = view(b"abcdefgh\n\nxy\n");
        assert_eq!(texts(&mut v, 3, 9), ["abc", "def", "gh", "", "xy"]);
        v.scroll(3, 3, 2);
        assert_eq!(texts(&mut v, 3, 2), ["", "xy"]);
        v.scroll(5, 3, 2); // already at the end
        assert_eq!(texts(&mut v, 3, 2), ["", "xy"]);
        v.scroll(-1, 3, 2);
        assert_eq!(texts(&mut v, 3, 2), ["gh", ""]);
        v.scroll(-9, 3, 2);
        assert_eq!(v.top(), 0);
    }

    #[test]
    fn goes_to_the_row_of_an_offset() {
        let (_d, mut v) = view(b"abcdefgh\nxy\n\nz\n");
        v.go_to(4, 3, 1);
        assert_eq!(texts(&mut v, 3, 1), ["def"]);
        v.go_to(99, 3, 2);
        assert_eq!(texts(&mut v, 3, 2), ["", "z"]);
    }

    #[test]
    fn exact_width_lines_have_no_empty_row() {
        let (_d, mut v) = view(b"abc\ndef\n");
        assert_eq!(texts(&mut v, 3, 9), ["abc", "def"]);
    }

    #[test]
    fn invalid_and_control_bytes_are_harmless() {
        let (_d, mut v) = view(b"a\x1b[2J\xffb\tc\r\n");
        assert_eq!(texts(&mut v, 80, 1), ["a\u{b7}[2J\u{fffd}b c"]);
    }

    #[test]
    fn binary_opens_as_hex() {
        let (_d, mut v) = view(b"\0AB");
        assert!(v.hex);
        assert!(texts(&mut v, 80, 1)[0].starts_with("0000000000  00 41 42 "));
        assert!(texts(&mut v, 80, 1)[0].ends_with("\u{b7}AB"));
    }

    #[test]
    fn search_finds_next_and_highlights() {
        let (_d, mut v) = view(b"one Two\nthree two\n");
        assert_eq!(v.search("two", 80, false, || true).unwrap(), Search::Found);
        assert_eq!(v.found, Some((4, 3)));
        assert_eq!(v.rows(80, 1)[0].highlight, Some((4, 7)));
        assert_eq!(v.search("two", 80, false, || true).unwrap(), Search::Found);
        assert_eq!(v.top(), 8);
        assert_eq!(v.search("two", 80, false, || true).unwrap(), Search::Continued);
        assert_eq!((v.found, v.top()), (Some((4, 3)), 0));
        assert_eq!(v.search("four", 80, false, || true).unwrap(), Search::NotFound);
    }

    #[test]
    fn search_goes_back() {
        let (_d, mut v) = view(b"aaa\nb\naa\n");
        let back = |v: &mut Viewer| (v.search("aa", 80, true, || true).unwrap(), v.found);
        assert_eq!(back(&mut v), (Search::Continued, Some((6, 2))));
        assert_eq!(v.top(), 6);
        // Matches may overlap, as when searching forwards.
        assert_eq!(back(&mut v), (Search::Found, Some((1, 2))));
        assert_eq!(back(&mut v), (Search::Found, Some((0, 2))));
        assert_eq!(back(&mut v), (Search::Continued, Some((6, 2))));
        v.toggle_hex();
        assert_eq!((back(&mut v), v.top()), ((Search::Found, Some((1, 2))), 0));
        // The only match is found again.
        assert_eq!(v.search("b", 80, true, || true).unwrap(), Search::Continued);
        assert_eq!(v.search("b", 80, true, || true).unwrap(), Search::Continued);
        assert_eq!(v.found, Some((4, 1)));
    }

    #[test]
    fn search_crosses_blocks_and_stops() {
        let block = SEARCH_BLOCK as usize;
        let mut data = vec![b'.'; 2 * block + 100];
        // Across the edge of a block from the start, and of one from the end.
        for at in [block - 1, data.len() - block - 1] {
            data[at..at + 3].copy_from_slice(b"two");
        }
        let places = [block as u64 - 1, (data.len() - block) as u64 - 1];
        let (_d, mut v) = view(&data);
        for (backwards, expected) in [(false, places), (true, [places[1], places[0]])] {
            v.found = None;
            v.top = if backwards { v.size } else { 0 };
            for place in expected {
                assert_eq!(v.search("two", 80, backwards, || true).unwrap(), Search::Found);
                assert_eq!(v.found, Some((place, 3)));
            }
            let before = (v.found, v.top());
            assert_eq!(v.search("none", 80, backwards, || true).unwrap(), Search::NotFound);
            assert_eq!(v.search("none", 80, backwards, || false).unwrap(), Search::Stopped);
            assert_eq!((v.found, v.top()), before);
        }
    }

    #[test]
    fn huge_line_terminates() {
        let (_d, mut v) = view(&vec![b'x'; 200_000]);
        v.wrap = false;
        v.to_end(80, 10);
        v.scroll(-20, 80, 10);
        assert!(!v.rows(80, 10).is_empty());
    }

    /// Rows as pieces of text with their colours, once highlighting is complete.
    fn coloured(v: &mut Viewer, width: usize) -> Vec<Vec<(String, Option<u8>)>> {
        let start = std::time::Instant::now();
        while v.is_highlighting() {
            assert!(start.elapsed().as_secs() < 20, "highlighting hangs");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let rows = v.rows(width, 10).into_iter().map(|r| {
            let chars: Vec<char> = r.text.chars().collect();
            let mut pieces = Vec::new();
            for (i, &(from, style)) in r.styles.iter().enumerate() {
                let to = r.styles.get(i + 1).map_or(chars.len(), |s| s.0);
                pieces.push((chars[from..to].iter().collect(), style.colour));
            }
            pieces
        });
        rows.collect()
    }

    fn colour_of(row: &[(String, Option<u8>)], text: &str) -> Option<u8> {
        row.iter().find(|(t, _)| t.contains(text)).unwrap_or_else(|| panic!("{text}: {row:?}")).1
    }

    #[test]
    fn highlights_syntax_at_the_right_places() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        // A byte order mark, a tab, wide characters, a line that isn't UTF-8, and a comment over
        // several lines.
        let mut text = "\u{feff}\tlet a = \"日本\"; // é\n".as_bytes().to_vec();
        text.extend(b"x \xff\n/* one\ntwo */ fn f() {}\n");
        std::fs::write(&path, text).unwrap();
        let mut v = Viewer::open(&path).unwrap();
        let rows = coloured(&mut v, 80);
        let (string, comment) = (colour_of(&rows[0], "日本"), colour_of(&rows[0], "// é"));
        assert!(string.is_some() && comment.is_some(), "{rows:?}");
        assert!(!rows[0].iter().any(|(t, c)| t.trim() == "a" && c.is_some()));
        assert_eq!(colour_of(&rows[2], "/* one"), comment);
        assert_eq!(colour_of(&rows[3], "two */"), comment);
        assert!(colour_of(&rows[3], "fn").is_some_and(|c| Some(c) != comment));
        // The same when a row starts in the middle of a line.
        v.scroll(2, 80, 1);
        v.wrap = true;
        let rows = coloured(&mut v, 4);
        assert_eq!(colour_of(&rows[1], "ne"), comment, "{rows:?}");
    }

    #[test]
    fn plain_text_and_binary_files_have_no_colours() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [("a.txt", "fn a() {}\n"), ("a.rs", "fn a() {}\0\n")] {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            let mut v = Viewer::open(&path).unwrap();
            assert!(coloured(&mut v, 80).iter().all(Vec::is_empty), "{name}");
        }
    }
}
