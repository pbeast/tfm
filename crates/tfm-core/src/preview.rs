//! Previews of files and folders, prepared on a thread of their own so that a slow disk or a
//! huge folder never holds up the user.

use crate::certificate;
use crate::files::{FileKind, Files, Meta, Source};
use crate::highlight::{Highlighter, Style};
use crate::panel::Kind;
use crate::platform::Platform;
use crate::render::{self, Document};
use crate::sftp::address;
use crate::svg::{self, Drawing};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Only the start of a file is previewed; the viewer shows the rest.
pub const MAX_BYTES: u64 = 256 * 1024;
const MAX_LINE: usize = 1000;
const TAB: usize = 4;
/// Moving quickly through a panel shouldn't read everything on the way.
const DELAY: Duration = Duration::from_millis(40);
const REPORT_INTERVAL: Duration = Duration::from_millis(100);

/// Pictures in archives are read into memory as a whole.
const MAX_ARCHIVED_IMAGE: u64 = 64 * 1024 * 1024;
/// Larger pictures are scaled down, to keep little in memory.
const MAX_PIXELS: u32 = 1600;
/// Decoding a photo can take hundreds of megabytes for a moment, so do one at a time.
static DECODING: Mutex<()> = Mutex::new(());

pub type Picture = DynamicImage;

/// A piece of text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderInfo {
    /// Total size of all files inside, at any depth.
    pub bytes: u64,
    pub files: u64,
    pub folders: u64,
    /// Folders that couldn't be read.
    pub unreadable: u64,
    /// Other volumes and folders that exist only in the cloud, which aren't counted.
    pub skipped: u64,
}

#[derive(Debug, Clone)]
pub enum Content {
    Loading,
    Text {
        lines: Vec<Vec<Piece>>,
        /// Name of the language, "Plain Text", or what the lines describe.
        language: String,
        /// Whether the file goes on.
        cut: bool,
        /// The rendered view, for types that have one.
        rendered: Option<Arc<Document>>,
        /// For an SVG file, the rendered view as a picture, if asked for.
        drawing: Option<Drawing>,
    },
    Folder(FolderInfo),
    Image {
        format: &'static str,
        width: u32,
        height: u32,
        /// Only if asked for, and once it is decoded.
        picture: Option<Arc<Picture>>,
        /// Why it can't be decoded.
        problem: Option<String>,
    },
    /// Not text.
    Binary,
    /// On a server. Only what the server says about it, because reading it could take long.
    Remote(Meta),
    /// Reading it would download it from the cloud.
    NotDownloaded,
    Error(String),
}

struct State {
    content: Content,
    done: bool,
}

struct Shared {
    state: Mutex<State>,
    cancelled: AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// The preview of one file or folder. Dropping it stops the work.
pub struct Preview {
    pub path: PathBuf,
    /// Size and date when it was read, to notice changes.
    pub stamp: (u64, Option<SystemTime>),
    shared: Arc<Shared>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Preview {
    /// Starts reading. With `old`, an earlier preview of the same item, that one stays visible
    /// until the new one is complete. `pictures` asks for the picture of an image, not just its
    /// description.
    pub fn start(
        files: impl Into<Files>,
        path: PathBuf,
        stamp: (u64, Option<SystemTime>),
        old: Option<&Preview>,
        pictures: bool,
    ) -> Preview {
        let content = old.map_or(Content::Loading, |o| o.shared.state().content.clone());
        let refresh = !matches!(content, Content::Loading);
        let state = Mutex::new(State { content, done: false });
        let shared = Arc::new(Shared { state, cancelled: AtomicBool::new(false) });
        let files = files.into();
        let platform = files.platform().clone();
        let worker = Worker { platform, files, shared: shared.clone(), refresh, pictures };
        let item = path.clone();
        thread::spawn(move || {
            thread::sleep(DELAY);
            if worker.shared.cancelled() {
                return;
            }
            let content = worker.read(&item);
            let mut state = worker.shared.state();
            state.content = content;
            state.done = true;
        });
        Preview { path, stamp, shared }
    }

    pub fn is_done(&self) -> bool {
        self.shared.state().done
    }

    /// The rendered view, if the file has one.
    pub fn document(&self) -> Option<Arc<Document>> {
        self.with(|content, _| match content {
            Content::Text { rendered, .. } => rendered.clone(),
            _ => None,
        })
    }

    /// The rendered view of an SVG file, if it was asked for.
    pub fn drawing(&self) -> Option<Drawing> {
        self.with(|content, _| match content {
            Content::Text { drawing, .. } => drawing.clone(),
            _ => None,
        })
    }

    /// Lets `f` see what is known so far.
    pub fn with<T>(&self, f: impl FnOnce(&Content, bool) -> T) -> T {
        let state = self.shared.state();
        f(&state.content, state.done)
    }
}

struct Worker {
    platform: Arc<dyn Platform>,
    files: Files,
    shared: Arc<Shared>,
    refresh: bool,
    pictures: bool,
}

impl Worker {
    fn show(&self, content: Content) {
        if !self.refresh {
            self.shared.state().content = content;
        }
    }

    fn read(&self, path: &Path) -> Content {
        let result = match self.files.archive_of(path) {
            _ if address::is_remote(path) => self.files.metadata(path, false).map(Content::Remote),
            // Whatever only has the name of a ZIP file is previewed like any other file.
            Some((archive, inner)) if inner.as_os_str().is_empty() => self
                .files
                .peek(&archive)
                .and_then(|a| self.archived_folder(&*a, &inner))
                .or_else(|_| self.on_disk(path)),
            Some((archive, inner)) => {
                self.files.peek(&archive).and_then(|a| match a.metadata(&inner, true)?.kind {
                    FileKind::Dir => self.archived_folder(&*a, &inner),
                    FileKind::File => self.file(path),
                    _ => Ok(Content::Binary),
                })
            }
            None => self.on_disk(path),
        };
        result.unwrap_or_else(|e| Content::Error(self.platform.explain_error(path, &e)))
    }

    fn on_disk(&self, path: &Path) -> io::Result<Content> {
        path.metadata().and_then(|meta| {
            if self.platform.is_offline(&meta) {
                Ok(Content::NotDownloaded)
            } else if meta.is_dir() {
                self.folder(path, &meta)
            } else if meta.is_file() {
                self.file(path)
            } else {
                // Opening a pipe would wait forever.
                Ok(Content::Binary)
            }
        })
    }

    fn archived_folder(&self, source: &dyn Source, path: &Path) -> io::Result<Content> {
        let mut info = FolderInfo::default();
        let mut folders = vec![path.to_path_buf()];
        while let Some(folder) = folders.pop() {
            if self.shared.cancelled() {
                return Ok(Content::Loading);
            }
            for entry in source.list(&folder)?.entries {
                if entry.kind == Kind::Dir {
                    info.folders += 1;
                    folders.push(folder.join(&entry.name));
                } else {
                    info.files += 1;
                    info.bytes += entry.size;
                }
            }
        }
        Ok(Content::Folder(info))
    }

    fn folder(&self, path: &Path, meta: &Metadata) -> io::Result<Content> {
        let mut info = FolderInfo::default();
        let mut last_report = Instant::now();
        let mut folders: Vec<PathBuf> = Vec::new();
        // The folder itself has to be readable; for those inside, failures are counted.
        let mut current = Some(fs::read_dir(path)?);
        while let Some(items) = current.take() {
            for item in items {
                if self.shared.cancelled() {
                    return Ok(Content::Loading);
                }
                // An item can disappear between listing and reading it.
                let Some((item, m)) = item.ok().and_then(|i| i.metadata().ok().map(|m| (i, m)))
                else {
                    continue;
                };
                if m.is_dir() {
                    info.folders += 1;
                    if self.platform.is_offline(&m) || !same_volume(meta, &m) {
                        info.skipped += 1;
                    } else {
                        folders.push(item.path());
                    }
                } else {
                    info.files += 1;
                    info.bytes += m.len();
                }
                if last_report.elapsed() > REPORT_INTERVAL {
                    self.show(Content::Folder(info.clone()));
                    last_report = Instant::now();
                }
            }
            while current.is_none()
                && let Some(next) = folders.pop()
            {
                current = fs::read_dir(next).ok();
                info.unreadable += u64::from(current.is_none());
            }
        }
        Ok(Content::Folder(info))
    }

    fn file(&self, path: &Path) -> io::Result<Content> {
        let mut bytes = Vec::new();
        self.files.read(path, &mut |r| r.take(MAX_BYTES + 1).read_to_end(&mut bytes).map(drop))?;
        let cut = bytes.len() as u64 > MAX_BYTES;
        if cut {
            // Drop the last line, which is probably incomplete.
            bytes.truncate(MAX_BYTES as usize);
            if let Some(end) = bytes.iter().rposition(|&b| b == b'\n') {
                bytes.truncate(end + 1);
            }
        }
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        if let Some(found) = certificate::describe(path, &bytes, now.as_secs() as i64) {
            let line = |l: &certificate::Line| clean(l.iter().map(|(s, text)| (*s, text.as_str())));
            let lines = found.lines.iter().map(line).collect();
            let language = found.kind;
            return Ok(Content::Text { lines, language, cut, rendered: None, drawing: None });
        }
        if bytes.contains(&0) {
            return Ok(self.image(path).unwrap_or(Content::Binary));
        }
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut highlighter = Highlighter::new(path, text.lines().next().unwrap_or_default());
        let language = highlighter.language().to_string();
        let plain = || text.split_inclusive('\n').map(|l| clean([(Style::default(), l)])).collect();
        let mut drawing = (self.pictures && svg::is_svg(path)).then_some(Drawing::Pending);
        if highlighter.is_plain() && drawing.is_none() {
            return Ok(Content::Text { lines: plain(), language, cut, rendered: None, drawing });
        }
        let render = render::renderer(path);
        let rendered = |colours| {
            let document = |r| Document::new(&bytes, r, colours, &self.shared.cancelled);
            render.map(document).map(Arc::new)
        };
        // Highlighting takes a moment, so show the text first.
        self.show(Content::Text {
            lines: plain(),
            language: language.clone(),
            cut,
            rendered: rendered(false),
            drawing: drawing.clone(),
        });
        if drawing.is_some() {
            drawing = Some(self.draw(path));
            self.show(Content::Text {
                lines: plain(),
                language: language.clone(),
                cut,
                rendered: None,
                drawing: drawing.clone(),
            });
        }
        let mut lines = Vec::new();
        for line in text.split_inclusive('\n') {
            if self.shared.cancelled() {
                return Ok(Content::Loading);
            }
            lines.push(clean(highlighter.line(line)));
        }
        Ok(Content::Text { lines, language, cut, rendered: rendered(true), drawing })
    }

    fn draw(&self, path: &Path) -> Drawing {
        let mut bytes = Vec::new();
        let limit = render::MAX_BYTES + 1;
        let read = self.files.read(path, &mut |r| r.take(limit).read_to_end(&mut bytes).map(drop));
        match read {
            Err(e) => Drawing::Failed(e.to_string()),
            Ok(()) if bytes.len() as u64 > render::MAX_BYTES => {
                Drawing::Failed("It is over 4 MB".into())
            }
            Ok(()) => svg::draw(bytes, &self.shared.cancelled),
        }
    }
}

impl Worker {
    /// `None` if it isn't an image in a known format.
    fn image(&self, path: &Path) -> Option<Content> {
        if !self.files.is_inside(path) {
            return self.decode(BufReader::new(File::open(path).ok()?));
        }
        // Decoding jumps back and forth, which compressed files don't allow.
        let mut bytes = Vec::new();
        let limit = MAX_ARCHIVED_IMAGE;
        self.files.read(path, &mut |r| r.take(limit).read_to_end(&mut bytes).map(drop)).ok()?;
        self.decode(Cursor::new(bytes))
    }

    fn decode(&self, file: impl BufRead + Seek) -> Option<Content> {
        let reader = ImageReader::new(file).with_guessed_format().ok()?;
        let format = match reader.format()? {
            image::ImageFormat::Bmp => "BMP",
            image::ImageFormat::Gif => "GIF",
            image::ImageFormat::Ico => "ICO",
            image::ImageFormat::Jpeg => "JPEG",
            image::ImageFormat::Png => "PNG",
            image::ImageFormat::Tiff => "TIFF",
            image::ImageFormat::WebP => "WebP",
            _ => return None,
        };
        let mut decoder = reader.into_decoder().ok()?;
        // Cameras save photos as the sensor sees them, with a note on how to turn them.
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let (mut width, mut height) = decoder.dimensions();
        if matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        ) {
            (width, height) = (height, width);
        }
        let content = |picture, problem| Content::Image { format, width, height, picture, problem };
        if !self.pictures {
            return Some(content(None, None));
        }
        self.show(content(None, None));
        let _one_at_a_time = DECODING.lock().unwrap_or_else(PoisonError::into_inner);
        if self.shared.cancelled() {
            return Some(Content::Loading);
        }
        Some(match DynamicImage::from_decoder(decoder) {
            Ok(mut picture) => {
                if width.max(height) > MAX_PIXELS {
                    picture = picture.thumbnail(MAX_PIXELS, MAX_PIXELS);
                }
                picture.apply_orientation(orientation);
                content(Some(Arc::new(picture)), None)
            }
            Err(e) => content(None, Some(e.to_string())),
        })
    }
}

#[cfg(unix)]
fn same_volume(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev()
}

#[cfg(not(unix))]
fn same_volume(_: &Metadata, _: &Metadata) -> bool {
    true
}

/// Makes a line safe to draw: no line end, no tabs, no control characters, not too long.
fn clean<'a>(parts: impl IntoIterator<Item = (Style, &'a str)>) -> Vec<Piece> {
    let mut column = 0;
    let mut line = Vec::new();
    for (style, text) in parts {
        let mut piece = Piece { text: String::new(), style };
        for c in text.trim_end_matches(['\r', '\n']).chars() {
            if column >= MAX_LINE {
                piece.text.push('…');
                line.push(piece);
                return line;
            }
            let width = if c == '\t' { TAB - column % TAB } else { 1 };
            match c {
                '\t' => piece.text.extend(std::iter::repeat_n(' ', width)),
                c if c.is_control() => piece.text.push('\u{b7}'),
                c => piece.text.push(c),
            }
            column += width;
        }
        if !piece.text.is_empty() {
            line.push(piece);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::native;

    fn preview(path: &Path) -> Content {
        preview_with(path, true)
    }

    fn preview_with(path: &Path, pictures: bool) -> Content {
        let p = Preview::start(native(), path.to_path_buf(), (0, None), None, pictures);
        let start = Instant::now();
        while !p.is_done() {
            assert!(start.elapsed() < Duration::from_secs(60), "preview hangs");
            thread::sleep(Duration::from_millis(5));
        }
        p.with(|c, _| c.clone())
    }

    fn text(content: &Content) -> (Vec<String>, &str, bool) {
        let Content::Text { lines, language, cut, .. } = content else { panic!("{content:?}") };
        let line = |l: &Vec<Piece>| l.iter().map(|p| p.text.as_str()).collect();
        (lines.iter().map(line).collect(), language, *cut)
    }

    #[test]
    fn highlights_by_name_and_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("a.rs", "fn main() {}\n", "Rust"),
            ("Cargo.toml", "[package]\n", "TOML"),
            ("a.ts", "const a: number = 1;\n", "TypeScript"),
            ("Makefile", "all:\n\techo\n", "Makefile"),
            ("script", "#!/bin/bash\necho hi\n", "Bourne Again Shell (bash)"),
        ];
        for (name, body, language) in cases {
            let path = dir.path().join(name);
            fs::write(&path, body).unwrap();
            let content = preview(&path);
            assert_eq!(text(&content).1, language, "{name}");
            let Content::Text { lines, .. } = content else { unreachable!() };
            assert!(
                lines.iter().flatten().any(|p| p.style.colour.is_some()),
                "{name} has no colour"
            );
        }
    }

    #[test]
    fn text_is_safe_to_draw() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, format!("\u{feff}a\tb\x1b[31m\r\n\n{}\n", "x".repeat(5000))).unwrap();
        let content = preview(&path);
        let (lines, language, cut) = text(&content);
        assert_eq!((&lines[0], &lines[1]), (&"a   b·[31m".into(), &String::new()));
        assert_eq!(lines[2].chars().count(), MAX_LINE + 1);
        assert_eq!((language, cut), ("Plain Text", false));
    }

    #[test]
    fn certificates_are_described() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.crt");
        fs::write(&path, include_bytes!("../tests/certs/chain.pem")).unwrap();
        let content = preview(&path);
        let (lines, kind, _) = text(&content);
        assert_eq!((lines[0].as_str(), kind), ("example.test", "2 certificates"));
    }

    #[test]
    fn long_files_are_cut_after_a_whole_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log");
        fs::write(&path, "0123456789\n".repeat(50_000)).unwrap();
        let content = preview(&path);
        let (lines, _, cut) = text(&content);
        assert!(cut);
        assert_eq!(lines.len() as u64, MAX_BYTES / 11);
        assert_eq!(lines.last().unwrap(), "0123456789");
    }

    #[test]
    fn counts_folders_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("one"), "123").unwrap();
        fs::write(dir.path().join("a/b/two"), "4567").unwrap();
        let (mut bytes, mut files) = (7, 2);
        if cfg!(unix) {
            // A loop, whose own size counts.
            let link = dir.path().join("a/loop");
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.path(), &link).unwrap();
            files += 1;
            bytes += link.symlink_metadata().unwrap().len();
        }
        let expected = FolderInfo { bytes, files, folders: 2, ..Default::default() };
        let Content::Folder(info) = preview(dir.path()) else { panic!("not a folder") };
        assert_eq!(info, expected);
    }

    #[test]
    fn images_by_content_scaled_down() {
        let dir = tempfile::tempdir().unwrap();
        // The name says nothing about the format.
        let path = dir.path().join("photo.dat");
        let picture = DynamicImage::new_rgb8(4000, 1000);
        for (format, name) in [
            (image::ImageFormat::Png, "PNG"),
            (image::ImageFormat::Jpeg, "JPEG"),
            (image::ImageFormat::Bmp, "BMP"),
        ] {
            picture.save_with_format(&path, format).unwrap();
            let Content::Image { format, width, height, picture, .. } = preview(&path) else {
                panic!("{name} is no image")
            };
            assert_eq!((format, width, height), (name, 4000, 1000));
            let picture = picture.unwrap();
            assert_eq!((picture.width(), picture.height()), (1600, 400));
        }
        let content = preview_with(&path, false);
        assert!(matches!(content, Content::Image { picture: None, problem: None, .. }));
        // Cut off in the middle.
        picture.save_with_format(&path, image::ImageFormat::Png).unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        assert!(matches!(preview(&path), Content::Image { picture: None, problem: Some(_), .. }));
    }

    #[test]
    fn svg_files_have_a_source_and_a_drawing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.SVG");
        // The preview shows only the start of the source, but draws all of it.
        let filler = "<!-- filler -->\n".repeat(20_000);
        let start = "<svg xmlns='http://www.w3.org/2000/svg' width='30' height='10'>\n";
        fs::write(&path, format!("{start}{filler}<path d='M0 0h9v9z'/></svg>")).unwrap();
        let content = preview(&path);
        let (lines, language, cut) = text(&content);
        assert_eq!((lines[0].as_str(), language, cut), (start.trim_end(), "XML", true));
        let Content::Text { drawing, .. } = &content else { unreachable!() };
        assert!(matches!(drawing, Some(Drawing::Ready { width: 30, height: 10, .. })));
        let Content::Text { drawing: None, .. } = preview_with(&path, false) else {
            panic!("nobody asked for a picture")
        };
        fs::write(&path, "<svg").unwrap();
        let Content::Text { drawing: Some(Drawing::Failed(_)), .. } = preview(&path) else {
            panic!("it is damaged")
        };
        // Other text has none.
        let path = dir.path().join("a.xml");
        fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
        assert!(matches!(preview(&path), Content::Text { drawing: None, .. }));
    }

    #[test]
    fn photos_are_turned_upright() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        DynamicImage::new_rgb8(40, 10).save(&path).unwrap();
        let jpeg = fs::read(&path).unwrap();
        // An EXIF block with one entry: orientation 6, "turn 90 degrees clockwise".
        let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut bytes = jpeg[..2].to_vec();
        bytes.extend([0xff, 0xe1, 0, exif.len() as u8 + 2]);
        bytes.extend(exif);
        bytes.extend(&jpeg[2..]);
        fs::write(&path, bytes).unwrap();
        let Content::Image { width, height, picture: Some(p), .. } = preview(&path) else {
            panic!("no picture")
        };
        assert_eq!((width, height, p.width(), p.height()), (10, 40, 10, 40));
    }

    #[test]
    fn binary_missing_and_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, [1, 0, 2]).unwrap();
        assert!(matches!(preview(&path), Content::Binary));
        assert!(matches!(preview(&dir.path().join("none")), Content::Error(_)));
        #[cfg(unix)]
        {
            let pipe = dir.path().join("pipe");
            assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            assert!(matches!(preview(&pipe), Content::Binary));
        }
    }
}
