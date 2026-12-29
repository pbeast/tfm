//! Markdown for the rendered view.

use crate::highlight::{Highlighter, Style};
use crate::render::{Align, Block, DIM, Prefix, Span, TableRow};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::sync::atomic::{AtomicBool, Ordering};

const TAB: usize = 4;
const HEADING: u8 = 6;
const CODE: u8 = 2;

pub fn blocks(text: &str, colours: bool, cancelled: &AtomicBool) -> Vec<Block> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut builder = Builder {
        colours,
        cancelled,
        blocks: Vec::new(),
        containers: Vec::new(),
        lists: Vec::new(),
        spans: Vec::new(),
        styles: Vec::new(),
        table: None,
        code: None,
        html: None,
        pictures: Vec::new(),
    };
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        builder.event(event, range.start);
    }
    builder.flush();
    builder.blocks
}

enum Container {
    Quote,
    /// Something with a marker before its first row, which is taken when used.
    Item {
        marker: Option<String>,
        width: usize,
    },
}

struct Code {
    language: String,
    text: String,
    offset: usize,
    /// Where each line starts in the source.
    lines: Vec<usize>,
}

struct Builder<'a> {
    colours: bool,
    cancelled: &'a AtomicBool,
    blocks: Vec<Block>,
    containers: Vec<Container>,
    /// The next number of each open list, or `None` for bullets.
    lists: Vec<Option<u64>>,
    spans: Vec<Span>,
    /// The styles of the open elements, each including the ones around it.
    styles: Vec<Style>,
    table: Option<(Vec<Align>, Vec<TableRow>)>,
    code: Option<Code>,
    html: Option<(String, usize)>,
    /// Address and first span of the open pictures.
    pictures: Vec<(String, usize)>,
}

impl Builder<'_> {
    fn event(&mut self, event: Event, at: usize) {
        match event {
            Event::Start(tag) => self.start(tag, at),
            Event::End(tag) => self.end(tag, at),
            Event::Text(text) => match &mut self.code {
                Some(code) => {
                    for line in text.split_inclusive('\n') {
                        if code.text.is_empty() || code.text.ends_with('\n') {
                            code.lines.push(at + (line.as_ptr() as usize - text.as_ptr() as usize));
                        }
                        code.text.push_str(line);
                    }
                }
                None => self.push(&text, at),
            },
            Event::Code(text) => {
                let style = Style { colour: Some(CODE), ..self.style() };
                self.push_styled(&text, style, at);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => self.push(&text, at),
            Event::Html(text) => match &mut self.html {
                Some((html, _)) => html.push_str(&text),
                None => self.push(&html_text(&text), at),
            },
            Event::InlineHtml(tag) => {
                let text = if tag.starts_with("<br") { "\n".into() } else { html_text(&tag) };
                self.push(&text, at);
            }
            Event::FootnoteReference(label) => self.push_styled(&format!("[{label}]"), DIM, at),
            Event::SoftBreak => self.push(" ", at),
            Event::HardBreak => self.push("\n", at),
            Event::Rule => {
                self.gap(at);
                let prefix = self.prefix();
                self.blocks.push(Block::Rule { prefix, offset: at });
            }
            Event::TaskListMarker(done) => {
                let sign = if done { "☑ " } else { "☐ " };
                match self.containers.last_mut() {
                    // Instead of the bullet, which is as wide.
                    Some(Container::Item { marker: Some(m), .. }) if m == "• " => {
                        *m = sign.into()
                    }
                    _ => self.push(sign, at),
                }
            }
        }
    }

    fn start(&mut self, tag: Tag, at: usize) {
        let style = self.style();
        match tag {
            Tag::Paragraph => self.gap(at),
            Tag::Heading { level, .. } => {
                self.gap(at);
                let level = level as usize;
                let colour = if level <= 2 { Some(HEADING) } else { None };
                self.styles.push(Style { colour, bold: true, underline: level == 1, ..style });
            }
            Tag::BlockQuote(kind) => {
                self.gap(at);
                self.containers.push(Container::Quote);
                if let Some(kind) = kind {
                    self.push_styled(&format!("{kind:?}"), Style { bold: true, ..style }, at);
                    self.flush();
                }
            }
            Tag::CodeBlock(kind) => {
                let language = match &kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split([' ', ',', '{']).next().unwrap_or_default()
                    }
                    CodeBlockKind::Indented => "",
                };
                self.start_code(language, at);
            }
            Tag::MetadataBlock(_) => self.start_code("yaml", at),
            Tag::HtmlBlock => {
                self.flush();
                self.html = Some((String::new(), at));
            }
            Tag::List(first) => {
                // Lists inside of lists stay close.
                match self.lists.is_empty() {
                    true => self.gap(at),
                    false => self.flush(),
                }
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => "• ".into(),
                };
                self.start_item(marker);
            }
            Tag::FootnoteDefinition(label) => {
                self.gap(at);
                self.start_item(format!("[{label}] "));
            }
            Tag::Table(columns) => {
                self.gap(at);
                let columns = columns.into_iter().map(|a| match a {
                    Alignment::Right => Align::Right,
                    Alignment::Center => Align::Center,
                    Alignment::None | Alignment::Left => Align::Left,
                });
                self.table = Some((columns.collect(), Vec::new()));
            }
            Tag::TableHead | Tag::TableRow => {
                if matches!(tag, Tag::TableHead) {
                    self.styles.push(Style { bold: true, ..style });
                }
                if let Some((_, rows)) = &mut self.table {
                    rows.push(TableRow { offset: at, cells: Vec::new() });
                }
            }
            Tag::TableCell => self.spans.clear(),
            Tag::Emphasis => self.styles.push(Style { italic: true, ..style }),
            Tag::Strong => self.styles.push(Style { bold: true, ..style }),
            Tag::Strikethrough => self.styles.push(Style { strike: true, ..style }),
            Tag::Link { .. } => self.styles.push(Style { underline: true, ..style }),
            Tag::Image { dest_url, .. } => {
                self.styles.push(DIM);
                self.push("[Picture: ", at);
                self.pictures.push((dest_url.to_string(), self.spans.len()));
            }
            // Not turned on in the options.
            Tag::Superscript
            | Tag::Subscript
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => {}
        }
    }

    fn end(&mut self, tag: TagEnd, at: usize) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => self.end_code(),
            TagEnd::HtmlBlock => {
                let (html, at) = self.html.take().unwrap_or_default();
                let text = html_text(&html);
                if !text.is_empty() {
                    self.gap(at);
                    self.push(&text, at);
                    self.flush();
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Item | TagEnd::FootnoteDefinition => {
                self.flush();
                // An empty item still has its marker.
                if matches!(self.containers.last(), Some(Container::Item { marker: Some(_), .. })) {
                    self.add_text(Vec::new(), at, false);
                }
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some((columns, rows)) = self.table.take() {
                    let prefix = self.prefix();
                    self.blocks.push(Block::Table { prefix, columns, rows });
                }
            }
            TagEnd::TableHead => {
                self.styles.pop();
            }
            TagEnd::TableRow => {}
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                if let Some(row) = self.table.as_mut().and_then(|(_, rows)| rows.last_mut()) {
                    row.cells.push(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                self.styles.pop();
            }
            TagEnd::Image => {
                let (address, first) = self.pictures.pop().unwrap_or_default();
                if self.spans.len() <= first {
                    let name = address.rsplit('/').next().unwrap_or_default().to_string();
                    self.push(&name, at);
                }
                self.push("]", at);
                self.styles.pop();
            }
            TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => {}
        }
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push(&mut self, text: &str, offset: usize) {
        self.push_styled(text, self.style(), offset);
    }

    fn push_styled(&mut self, text: &str, style: Style, offset: usize) {
        let text: String = text.replace('\t', " ").chars().map(visible).collect();
        if !text.is_empty() {
            self.spans.push(Span { text, style, offset });
        }
    }

    fn start_item(&mut self, marker: String) {
        let width = marker.chars().count();
        self.containers.push(Container::Item { marker: Some(marker), width });
    }

    /// What the open quotes and lists put before a block. Uses up the markers.
    fn prefix(&mut self) -> Prefix {
        let mut prefix = Prefix::default();
        for container in &mut self.containers {
            match container {
                Container::Quote => {
                    prefix.first.push_str("│ ");
                    prefix.rest.push_str("│ ");
                }
                Container::Item { marker, width } => {
                    let blank = " ".repeat(*width);
                    prefix.first.push_str(marker.take().as_ref().unwrap_or(&blank));
                    prefix.rest.push_str(&blank);
                }
            }
        }
        prefix
    }

    fn add_text(&mut self, spans: Vec<Span>, offset: usize, code: bool) {
        let mut prefix = self.prefix();
        if code {
            prefix.first.push_str("  ");
            prefix.rest.push_str("  ");
        }
        self.blocks.push(Block::Text { prefix, offset, spans, code });
    }

    /// Ends the text collected so far.
    fn flush(&mut self) {
        if !self.spans.is_empty() {
            let spans = std::mem::take(&mut self.spans);
            self.add_text(spans.clone(), spans[0].offset, false);
        }
    }

    /// An empty line before a block, unless there is one or it is the first.
    fn gap(&mut self, at: usize) {
        self.flush();
        let is_gap = |b: &Block| {
            matches!(b, Block::Text { prefix, spans, .. }
                if spans.is_empty() && prefix.first.chars().all(|c| c == '│' || c == ' '))
        };
        if self.blocks.last().is_none_or(is_gap) {
            return;
        }
        let bars = self.containers.iter().map(|c| match c {
            Container::Quote => "│ ".to_string(),
            Container::Item { width, .. } => " ".repeat(*width),
        });
        let first = bars.collect::<String>().trim_end().to_string();
        let prefix = Prefix { rest: first.clone(), first };
        let offset = at.saturating_sub(1);
        self.blocks.push(Block::Text { prefix, offset, spans: Vec::new(), code: false });
    }

    fn start_code(&mut self, language: &str, at: usize) {
        self.gap(at);
        let language = language.to_string();
        self.code = Some(Code { language, text: String::new(), offset: at, lines: Vec::new() });
    }

    fn end_code(&mut self) {
        let Some(code) = self.code.take() else { return };
        let mut highlighter = Highlighter::for_language(&code.language).filter(|_| self.colours);
        if code.text.is_empty() {
            self.add_text(Vec::new(), code.offset, true);
        }
        for (line, &offset) in code.text.split_inclusive('\n').zip(&code.lines) {
            if self.cancelled.load(Ordering::Relaxed) {
                highlighter = None;
            }
            let pieces = match &mut highlighter {
                Some(h) => h.line(line),
                None => vec![(Style::default(), line)],
            };
            let mut spans = Vec::new();
            let (mut at, mut column) = (offset, 0);
            for (style, piece) in pieces {
                let mut text = String::new();
                for c in piece.trim_end_matches(['\r', '\n']).chars() {
                    let width = if c == '\t' { TAB - column % TAB } else { 1 };
                    match c {
                        '\t' => text.extend(std::iter::repeat_n(' ', width)),
                        c => text.push(visible(c)),
                    }
                    column += width;
                }
                spans.push(Span { text, style, offset: at });
                at += piece.len();
            }
            self.add_text(spans, offset, true);
        }
    }
}

/// Control characters could do anything to the terminal.
fn visible(c: char) -> char {
    if c.is_control() && c != '\n' { '\u{b7}' } else { c }
}

/// The text in a piece of HTML: no tags or comments, and descriptions instead of pictures.
fn html_text(html: &str) -> String {
    const BREAKS: [&str; 14] = [
        "br", "/p", "/div", "/li", "/tr", "/table", "/summary", "/h1", "/h2", "/h3", "/h4", "/h5",
        "/h6", "hr",
    ];
    // Line ends in HTML mean nothing; only tags break lines.
    let html = html.replace(['\r', '\n'], " ");
    let mut text = String::new();
    let mut rest = html.as_str();
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        rest = &rest[start..];
        let is_comment = rest.starts_with("<!--");
        let end = if is_comment { "-->" } else { ">" };
        let Some(length) = rest.find(end) else {
            // An open comment hides the rest; a lone "<" is just text.
            if is_comment {
                rest = "";
            }
            break;
        };
        let tag = &rest[1..length];
        rest = &rest[length + end.len()..];
        let name = tag.split([' ', '\t']).next().unwrap_or_default();
        let name = name.trim_end_matches('/').to_ascii_lowercase();
        if BREAKS.contains(&name.as_str()) {
            text.push('\n');
        } else if name == "img" {
            let quoted = |quote| tag.split_once(&format!("alt={quote}"))?.1.split(quote).next();
            if let Some(alt) = quoted('"').or(quoted('\'')).filter(|a| !a.trim().is_empty()) {
                text.push_str(&format!("[Picture: {alt}]"));
            }
        }
    }
    text.push_str(rest);
    for (code, c) in
        [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&nbsp;", " "), ("&amp;", "&")]
    {
        text = text.replace(code, c);
    }
    let lines = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    lines.filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}
