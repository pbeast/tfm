//! SVG files as pictures, for the preview and the viewer.

use crate::preview::Picture;
use crate::render::MAX_BYTES;
use image::{ImageReader, RgbImage};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{FontdbResolver, ImageHrefResolver, Options, Resolvers, Tree};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;

/// Length of the longer side. An SVG has no pixels of its own, so small icons become large, too.
const PIXELS: f32 = 1600.0;
/// For pictures inside the SVG: a small file can unpack to gigabytes.
const MAX_EMBEDDED_PIXELS: u64 = 64_000_000;
/// Elements can be nested so deeply that the usual stack isn't enough, which would end tfm.
const STACK: usize = 64 * 1024 * 1024;

/// Drawing can take long and much memory, and can't be stopped, so do one at a time.
static DRAWING: Mutex<()> = Mutex::new(());
/// The system's fonts are read when the first text is drawn.
static FONTS: LazyLock<FontdbResolver> = LazyLock::new(FontdbResolver::system);

#[derive(Debug, Clone)]
pub enum Drawing {
    /// It is on its way.
    Pending,
    Ready {
        picture: Arc<Picture>,
        /// The size that the file names.
        width: u32,
        height: u32,
    },
    /// Why it can't be drawn.
    Failed(String),
}

impl Drawing {
    pub fn picture(&self) -> Option<&Arc<Picture>> {
        match self {
            Drawing::Ready { picture, .. } => Some(picture),
            _ => None,
        }
    }
}

/// Whether the name is that of an SVG file.
pub fn is_svg(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Draws an SVG. Nothing outside of the file is read, except for the system's fonts.
pub fn draw(bytes: Vec<u8>, cancelled: &AtomicBool) -> Drawing {
    let _one_at_a_time = DRAWING.lock().unwrap_or_else(PoisonError::into_inner);
    if cancelled.load(Ordering::Relaxed) {
        return Drawing::Pending;
    }
    let thread = thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || draw_here(&bytes).unwrap_or_else(Drawing::Failed));
    match thread.map(thread::JoinHandle::join) {
        Ok(Ok(drawing)) => drawing,
        Ok(Err(_)) => Drawing::Failed("The file is damaged".into()),
        Err(e) => Drawing::Failed(e.to_string()),
    }
}

fn draw_here(bytes: &[u8]) -> Result<Drawing, String> {
    let embedded = ImageHrefResolver::default_data_resolver();
    let resolvers = Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(move |kind, data, options, resolvers| {
                is_reasonable(&data).then(|| embedded(kind, data, options, resolvers))?
            }),
            // Looking at a file must not open others, which may even be on a server.
            resolve_string: Box::new(|_, _, _| None),
        },
        font: &*FONTS,
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let tree =
        Tree::from_data(bytes, &Options::default(), &resolvers).map_err(|e| e.to_string())?;
    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = PIXELS / width.max(height);
    let pixels = |length: f32| ((length * scale).round() as u32).max(1);
    let mut pixmap = Pixmap::new(pixels(width), pixels(height)).ok_or("It has no size")?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let picture = Arc::new(Picture::ImageRgb8(on_background(&pixmap)));
    Ok(Drawing::Ready { picture, width: width.ceil() as u32, height: height.ceil() as u32 })
}

/// Whether a picture inside the SVG can be unpacked. Anything but a picture can.
fn is_reasonable(data: &[u8]) -> bool {
    let Ok(reader) = ImageReader::new(Cursor::new(data)).with_guessed_format() else {
        return false;
    };
    if reader.format().is_none() {
        return true;
    }
    let size = reader.into_dimensions();
    size.is_ok_and(|(w, h)| u64::from(w) * u64::from(h) <= MAX_EMBEDDED_PIXELS)
}

/// Puts the drawing on white, as browsers do, or on black if it is nearly white itself. Otherwise
/// black icons couldn't be seen in a dark terminal.
fn on_background(pixmap: &Pixmap) -> RgbImage {
    let (mut light, mut visible) = (0, 0);
    for p in pixmap.pixels() {
        // The colours are already multiplied by the opacity.
        light += (u64::from(p.red()) + u64::from(p.green()) + u64::from(p.blue())) / 3;
        visible += u64::from(p.alpha());
    }
    let background: u8 = if light * 10 > visible * 9 { 0 } else { 255 };
    let mut pixels = pixmap.pixels().iter();
    RgbImage::from_fn(pixmap.width(), pixmap.height(), |_, _| {
        let Some(p) = pixels.next() else { return image::Rgb([background; 3]) };
        let rest = background.min(255 - p.alpha());
        image::Rgb([p.red(), p.green(), p.blue()].map(|c| c.saturating_add(rest)))
    })
}

/// Draws a file for the viewer, on a thread of its own.
pub struct Rendering {
    state: Arc<Mutex<Drawing>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Rendering {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Rendering {
    pub fn start(path: PathBuf) -> Rendering {
        let state = Arc::new(Mutex::new(Drawing::Pending));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = (state.clone(), cancelled.clone());
        thread::spawn(move || {
            let (state, cancelled) = worker;
            let mut bytes = Vec::new();
            let read = File::open(path).and_then(|f| f.take(MAX_BYTES).read_to_end(&mut bytes));
            let drawing = match read {
                Ok(_) => draw(bytes, &cancelled),
                Err(e) => Drawing::Failed(e.to_string()),
            };
            *state.lock().unwrap_or_else(PoisonError::into_inner) = drawing;
        });
        Rendering { state, cancelled }
    }

    pub fn drawing(&self) -> Drawing {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn is_done(&self) -> bool {
        !matches!(self.drawing(), Drawing::Pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(svg: &str) -> Drawing {
        draw(svg.into(), &AtomicBool::new(false))
    }

    fn picture(svg: &str) -> RgbImage {
        match drawn(svg) {
            Drawing::Ready { picture, .. } => picture.to_rgb8(),
            other => panic!("{other:?}"),
        }
    }

    fn icon(content: &str) -> String {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
             width='20' height='10'>{content}</svg>"
        )
    }

    #[test]
    fn small_drawings_become_large() {
        let drawing = drawn(&icon("<rect width='10' height='10' fill='#f00'/>"));
        let Drawing::Ready { picture, width: 20, height: 10 } = drawing else {
            panic!("{drawing:?}")
        };
        let picture = picture.to_rgb8();
        assert_eq!(picture.dimensions(), (1600, 800));
        assert_eq!((picture[(100, 100)].0, picture[(1500, 100)].0), ([255, 0, 0], [255; 3]));
    }

    #[test]
    fn the_background_makes_it_visible() {
        let shape = |colour| icon(&format!("<rect width='10' height='10' fill='{colour}'/>"));
        for (colour, background) in [("black", 255), ("gray", 255), ("white", 0)] {
            assert_eq!(picture(&shape(colour))[(1500, 100)].0, [background; 3], "{colour}");
        }
        let half = picture(&icon("<rect width='10' height='10' fill='black' opacity='0.5'/>"));
        assert!((126..=129).contains(&half[(100, 100)].0[0]));
        assert_eq!(picture(&icon(""))[(0, 0)].0, [255; 3], "empty");
    }

    #[test]
    fn text_is_drawn() {
        let picture = picture(&icon("<text x='1' y='9' font-size='9'>MM</text>"));
        assert!(picture.pixels().any(|p| p.0 == [0; 3]));
    }

    #[test]
    fn other_files_are_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])).save(&path).unwrap();
        let link = format!("<image xlink:href='{}' width='20' height='10'/>", path.display());
        assert!(picture(&icon(&link)).pixels().all(|p| p.0 == [255; 3]));
    }

    #[test]
    fn embedded_pictures_have_a_limit() {
        // A picture of 1 × 1 pixel, and the start of one of 60,000 × 60,000.
        let png = |width: u32| {
            let mut bytes = Cursor::new(Vec::new());
            RgbImage::new(1, 1).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let mut bytes = bytes.into_inner();
            bytes[16..20].copy_from_slice(&width.to_be_bytes());
            bytes[20..24].copy_from_slice(&width.to_be_bytes());
            let mut crc = !0u32;
            for byte in &bytes[12..29] {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
            bytes
        };
        assert!(is_reasonable(&png(1)));
        assert!(!is_reasonable(&png(60_000)));
        assert!(is_reasonable(icon("").as_bytes()));
    }

    #[test]
    fn odd_files_are_harmless() {
        for svg in ["", "text", "<svg", "<html/>", "<svg xmlns='http://www.w3.org/2000/svg'"] {
            assert!(matches!(drawn(svg), Drawing::Failed(_)), "{svg}");
        }
        for depth in [1000, 100_000] {
            // Whether it is refused or drawn, tfm goes on.
            drawn(&icon(&format!(
                "{}<path/>{}",
                "<g opacity='.9'>".repeat(depth),
                "</g>".repeat(depth)
            )));
        }
        let line = "<svg xmlns='http://www.w3.org/2000/svg' width='100000' height='1'/>";
        assert_eq!(picture(line).dimensions(), (1600, 1));
        // Elements that refer to others, each doubling what is drawn.
        let mut doubling = "<g id='a0'><path d='M0 0h1v1z'/></g>".to_string();
        for i in 1..60 {
            let use_ = format!("<use xlink:href='#a{}'/>", i - 1);
            doubling += &format!("<g id='a{i}'>{use_}{use_}</g>");
        }
        drawn(&icon(&doubling));
    }
}
