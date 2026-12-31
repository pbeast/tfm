//! Showing pictures with the terminal's own image protocol: Kitty, iTerm2 or Sixel. Terminals
//! without one get a description instead (see `draw`).

use ratatui::layout::{Rect, Size};
use ratatui_image::FilterType;
use ratatui_image::Resize;
use ratatui_image::picker::cap_parser::{Parser, QueryStdioOptions};
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::protocol::kitty::Kitty;
use std::io::{Write, stdout};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use tfm_core::preview::Picture;

#[derive(Default)]
pub struct Images {
    asked: bool,
    /// Only for terminals that can show images.
    picker: Option<Picker>,
    current: Option<Current>,
    /// Whether the next drawing shows the current picture.
    visible: bool,
    count: u8,
}

/// The picture for the terminal, or `None` if preparing it failed.
type Prepared = Option<Protocol>;

struct Current {
    picture: Arc<Picture>,
    room: Size,
    /// What the terminal calls it, for Kitty's protocol.
    id: u32,
    waiting: Option<Receiver<Prepared>>,
    prepared: Prepared,
}

impl Images {
    /// Asks the terminal, once, what it supports. It answers on the standard input, so nothing
    /// else may read that in the meantime.
    pub fn detect(&mut self) {
        if self.asked {
            return;
        }
        self.asked = true;
        // Kitty's protocol sends raw pixels, which is slow in remote sessions.
        let options = QueryStdioOptions { kitty_compression: true, ..Default::default() };
        self.picker = Picker::from_query_stdio_with_options(options)
            .ok()
            .filter(|p| p.protocol_type() != ProtocolType::Halfblocks);
    }

    #[cfg(test)]
    pub fn pretend(&mut self, protocol: ProtocolType) {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(protocol);
        self.asked = true;
        self.picker = Some(picker);
    }

    pub fn supported(&self) -> bool {
        self.picker.is_some()
    }

    pub fn is_waiting(&self) -> bool {
        self.current.as_ref().is_some_and(|c| c.waiting.is_some())
    }

    /// Whether this picture was prepared, even if that failed.
    pub fn is_ready(&self, picture: &Arc<Picture>) -> bool {
        self.current.as_ref().is_some_and(|c| Arc::ptr_eq(&c.picture, picture))
            && !self.is_waiting()
    }

    /// Prepares the wanted picture for a space of `room`. Returns whether a picture has to
    /// disappear from the screen, which takes clearing it.
    pub fn update(&mut self, wanted: Option<(Arc<Picture>, Size)>) -> bool {
        let was_visible = self.visible;
        self.visible = false;
        let Some((picture, room)) = wanted else { return was_visible };
        let same = |c: &Current| Arc::ptr_eq(&c.picture, &picture) && c.room == room;
        let changed = !self.current.as_ref().is_some_and(same);
        if changed {
            self.forget();
            self.prepare(picture, room);
        }
        if let Some(c) = &mut self.current {
            if let Some(result) = c.waiting.as_ref().map(Receiver::try_recv)
                && !matches!(result, Err(TryRecvError::Empty))
            {
                c.prepared = result.ok().flatten();
                c.waiting = None;
            }
            self.visible = c.prepared.is_some();
        }
        was_visible && (changed || !self.visible)
    }

    fn prepare(&mut self, picture: Arc<Picture>, room: Size) {
        let Some(picker) = self.picker.clone() else { return };
        self.count = self.count.wrapping_add(1);
        // Different from other instances of tfm in the same terminal, and never 0.
        let id = (std::process::id() << 8) | u32::from(self.count) | 1 << 31;
        let (send, receive) = channel();
        let source = picture.clone();
        thread::spawn(move || send.send(prepare(&picker, &source, room, id)));
        self.current = Some(Current { picture, room, id, waiting: Some(receive), prepared: None });
    }

    /// Forgets the prepared picture, also in the terminal's memory.
    pub fn forget(&mut self) {
        self.visible = false;
        if let (Some(c), Some(picker)) = (self.current.take(), &self.picker)
            && let Some(Protocol::Kitty(_)) = c.prepared
        {
            let (start, escape, end) = Parser::tmux_start_escape_end(picker.tmux_detected());
            let mut out = stdout();
            let _ = write!(out, "{start}{escape}_Ga=d,d=I,i={},q=2{escape}\\{end}", c.id);
            let _ = out.flush();
        }
    }

    /// The picture to draw, and where in the area.
    pub fn visible(&self, area: Rect) -> Option<(&Protocol, Rect)> {
        let protocol = self.current.as_ref()?.prepared.as_ref().filter(|_| self.visible)?;
        let size = protocol.size();
        let fits = size.width <= area.width && size.height <= area.height;
        let x = area.x + area.width.saturating_sub(size.width) / 2;
        fits.then_some((protocol, Rect::new(x, area.y, size.width, size.height)))
    }
}

/// Scales the picture down if it is larger than the room, and encodes it.
fn prepare(picker: &Picker, picture: &Picture, room: Size, id: u32) -> Prepared {
    let font = picker.font_size();
    let (cell_w, cell_h) = (u32::from(font.width.max(1)), u32::from(font.height.max(1)));
    let (max_w, max_h) = (u32::from(room.width) * cell_w, u32::from(room.height) * cell_h);
    let image = if picture.width() > max_w || picture.height() > max_h {
        picture.resize(max_w, max_h, FilterType::Triangle)
    } else {
        picture.clone()
    };
    if picker.protocol_type() != ProtocolType::Kitty {
        return picker.new_protocol(image, room, Resize::Fit(None)).ok();
    }
    // Made here rather than by the picker, to know the id. Kitty stretches an image to whole
    // cells, so fill up the last ones with nothing.
    let (columns, rows) = (image.width().div_ceil(cell_w), image.height().div_ceil(cell_h));
    let mut canvas = Picture::new_rgba8(columns * cell_w, rows * cell_h);
    image::imageops::overlay(&mut canvas, &image, 0, 0);
    let size = Size::new(columns as u16, rows as u16);
    let compress = picker.capabilities().contains(&Capability::KittyCompression);
    Kitty::new(canvas, size, id, picker.tmux_detected(), compress, false).ok().map(Protocol::Kitty)
}
