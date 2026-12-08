// Streams a single top-level window by cropping the monitor capture to its bounds, and keeps
// remote input inside it. Windows only.
use super::{
    display_service,
    service::GenericService,
    video_service::{make_display_changed_msg, CapturerInfo, VideoSource},
    *,
};
use crate::{
    common::input::{MOUSE_TYPE_DOWN, MOUSE_TYPE_MASK, MOUSE_TYPE_MOVE, MOUSE_TYPE_MOVE_RELATIVE},
    platform::windows_window_capture as win,
};
use hbb_common::anyhow::anyhow;
use scrap::{Frame, PixelBuffer, TraitCapturer, TraitPixelBuffer};
use std::io;

// Smaller crops are not worth an encoder and can be refused by hardware encoders.
const MIN_CROP_SIZE: i32 = 64;

struct Selection {
    conn_id: i32,
    window: u64,
}

lazy_static::lazy_static! {
    static ref SELECTION: Mutex<Option<Selection>> = Default::default();
    // Display index -> crop (x, y, width, height) of its running capturer.
    static ref CROPPED: Mutex<HashMap<usize, (i32, i32, usize, usize)>> = Default::default();
}

fn selected_window() -> Option<u64> {
    let window = SELECTION.lock().unwrap().as_ref()?.window;
    win::is_valid_window(window).then_some(window)
}

pub fn window_list_msg() -> Message {
    let mut misc = Misc::new();
    misc.set_window_list(WindowList {
        windows: win::list_windows(),
        selected: selected_window().unwrap_or(0),
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

// `window == 0` goes back to the whole display.
pub fn select_window(conn_id: i32, window: u64) {
    if window == 0 || !win::is_valid_window(window) {
        *SELECTION.lock().unwrap() = None;
        return;
    }
    win::restore_and_focus(window);
    *SELECTION.lock().unwrap() = Some(Selection { conn_id, window });
}

pub fn on_connection_closed(conn_id: i32) {
    let mut lock = SELECTION.lock().unwrap();
    if lock.as_ref().map(|s| s.conn_id) == Some(conn_id) {
        *lock = None;
    }
}

fn crop_for_display(display_idx: usize) -> Option<(i32, i32, usize, usize)> {
    let window = selected_window()?;
    if win::is_minimized(window) {
        return None;
    }
    let (left, top, right, bottom) = win::window_rect(window)?;
    let d = display_service::get_display_info(display_idx)?;
    let (cx, cy) = (left + (right - left) / 2, top + (bottom - top) / 2);
    if cx < d.x || cx >= d.x + d.width || cy < d.y || cy >= d.y + d.height {
        return None;
    }
    let left = left.max(d.x);
    let top = top.max(d.y);
    let right = right.min(d.x + d.width);
    let bottom = bottom.min(d.y + d.height);
    // YUV 4:2:0 encoders need even dimensions.
    let width = (right - left) & !1;
    let height = (bottom - top) & !1;
    if width < MIN_CROP_SIZE || height < MIN_CROP_SIZE {
        return None;
    }
    Some((left, top, width as usize, height as usize))
}

fn send_display_msg(sp: &GenericService, msg: Message) {
    let msg = Arc::new(msg);
    sp.send_shared(msg.clone());
    // A new subscriber may join before the first frame.
    sp.snapshot(move |sps| {
        sps.send_shared(msg.clone());
        Ok(())
    })
    .ok();
}

// Wraps the monitor capturer of `display_idx` when the selected window is on it, and tells
// the controller the new geometry. Called once per capturer creation.
pub(super) fn try_crop(
    sp: &GenericService,
    source: VideoSource,
    display_idx: usize,
    mut c: CapturerInfo,
) -> CapturerInfo {
    if source != VideoSource::Monitor {
        return c;
    }
    let crop = crop_for_display(display_idx).filter(|(x, y, w, h)| {
        *x >= c.origin.0
            && *y >= c.origin.1
            && (*x - c.origin.0) as usize + *w <= c.width
            && (*y - c.origin.1) as usize + *h <= c.height
    });
    let Some((x, y, width, height)) = crop else {
        if CROPPED.lock().unwrap().remove(&display_idx).is_some() {
            if let Some(msg) = make_display_changed_msg(display_idx, None, VideoSource::Monitor) {
                send_display_msg(sp, msg);
            }
        }
        return c;
    };
    #[allow(unused_mut)]
    let mut inner = c.capturer;
    #[cfg(feature = "vram")]
    {
        inner.set_output_texture(false);
        scrap::vram::VRamEncoder::set_not_use(sp.name(), true);
    }
    c.capturer = Box::new(CropCapturer {
        inner,
        x: (x - c.origin.0) as usize,
        y: (y - c.origin.1) as usize,
        width,
        height,
        buf: Vec::new(),
    });
    c.origin = (x, y);
    c.width = width;
    c.height = height;
    CROPPED
        .lock()
        .unwrap()
        .insert(display_idx, (x, y, width, height));
    let info = DisplayInfo {
        x,
        y,
        width: width as _,
        height: height as _,
        online: true,
        ..Default::default()
    };
    if let Some(msg) = make_display_changed_msg(display_idx, Some(info), VideoSource::Monitor) {
        send_display_msg(sp, msg);
    }
    log::info!(
        "capture window region of display {}: ({}, {}) {}x{}",
        display_idx,
        x,
        y,
        width,
        height
    );
    c
}

// `Some` replaces the regular display-change check: the crop owns the geometry while active,
// and a moved, resized, closed or (de)selected window restarts the capturer.
pub(super) fn check_changed(display_idx: usize) -> Option<ResultType<()>> {
    let current = CROPPED.lock().unwrap().get(&display_idx).copied();
    let wanted = crop_for_display(display_idx);
    match (current, wanted) {
        (None, None) => None,
        (Some(a), Some(b)) if a == b => Some(Ok(())),
        _ => Some(Err(anyhow!("SWITCH"))),
    }
}

fn inside(rect: (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    x >= rect.0 && x < rect.2 && y >= rect.1 && y < rect.3
}

// Returns false to drop the event.
pub fn filter_mouse(evt: &mut MouseEvent) -> bool {
    let Some(window) = selected_window() else {
        return true;
    };
    if win::is_minimized(window) {
        return false;
    }
    let Some(rect) = win::window_rect(window) else {
        return false;
    };
    match evt.mask & MOUSE_TYPE_MASK {
        MOUSE_TYPE_MOVE => {
            evt.x = evt.x.clamp(rect.0, rect.2 - 1);
            evt.y = evt.y.clamp(rect.1, rect.3 - 1);
        }
        // A delta cannot be confined without knowing where it lands.
        MOUSE_TYPE_MOVE_RELATIVE => return false,
        MOUSE_TYPE_DOWN => {
            if let Some((x, y)) = crate::platform::windows::get_cursor_pos() {
                if !inside(rect, x, y) {
                    return false;
                }
            }
            if !win::is_foreground(window) {
                win::restore_and_focus(window);
            }
        }
        _ => {}
    }
    true
}

fn has_modifier(evt: &KeyEvent, keys: &[ControlKey]) -> bool {
    evt.modifiers
        .iter()
        .any(|m| m.enum_value().map(|k| keys.contains(&k)).unwrap_or(false))
}

// Returns false to drop the event.
pub fn filter_key(evt: &KeyEvent) -> bool {
    let Some(window) = selected_window() else {
        return true;
    };
    // Keys that switch to another window or open the Start menu.
    let escapes = match &evt.union {
        Some(key_event::Union::ControlKey(k)) => match k.enum_value() {
            Ok(ControlKey::Meta | ControlKey::RWin) => true,
            Ok(ControlKey::Tab) => has_modifier(evt, &[ControlKey::Alt, ControlKey::RAlt]),
            Ok(ControlKey::Escape) => has_modifier(
                evt,
                &[
                    ControlKey::Alt,
                    ControlKey::RAlt,
                    ControlKey::Control,
                    ControlKey::RControl,
                ],
            ),
            _ => false,
        },
        // Windows scancodes of the left and right Windows keys.
        Some(key_event::Union::Chr(c)) if evt.mode.enum_value() == Ok(KeyboardMode::Map) => {
            *c == 0xE05B || *c == 0xE05C
        }
        _ => false,
    };
    if escapes {
        return false;
    }
    if (evt.down || evt.press) && !win::is_foreground(window) {
        win::restore_and_focus(window);
    }
    true
}

struct CropCapturer {
    inner: Box<dyn TraitCapturer>,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    buf: Vec<u8>,
}

impl TraitCapturer for CropCapturer {
    fn frame<'a>(&'a mut self, timeout: std::time::Duration) -> io::Result<Frame<'a>> {
        let pixfmt = match self.inner.frame(timeout)? {
            Frame::PixelBuffer(pb) => {
                let fmt = pb.pixfmt();
                let bpp = fmt.bytes_per_pixel();
                let stride = pb.stride().first().copied().unwrap_or(0);
                let data = pb.data();
                let row_len = self.width * bpp;
                if bpp != 4
                    || self.x + self.width > pb.width()
                    || self.y + self.height > pb.height()
                    || stride < pb.width() * bpp
                    || data.len() < (self.y + self.height - 1) * stride + (self.x * bpp) + row_len
                {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        "frame does not contain the window region",
                    ));
                }
                self.buf.resize(row_len * self.height, 0);
                for row in 0..self.height {
                    let src = (self.y + row) * stride + self.x * bpp;
                    self.buf[row * row_len..(row + 1) * row_len]
                        .copy_from_slice(&data[src..src + row_len]);
                }
                fmt
            }
            Frame::Texture(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "texture frames cannot be cropped",
                ));
            }
        };
        Ok(Frame::PixelBuffer(PixelBuffer::new(
            &self.buf,
            pixfmt,
            self.width,
            self.height,
        )))
    }

    fn is_gdi(&self) -> bool {
        self.inner.is_gdi()
    }

    fn set_gdi(&mut self) -> bool {
        self.inner.set_gdi()
    }

    #[cfg(feature = "vram")]
    fn device(&self) -> scrap::AdapterDevice {
        self.inner.device()
    }

    #[cfg(feature = "vram")]
    fn set_output_texture(&mut self, _texture: bool) {
        self.inner.set_output_texture(false);
    }
}
