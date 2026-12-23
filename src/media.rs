// 27. Pictures in the terminal
//
// Ghostty's engine already keeps the images of the kitty graphics protocol (ESC _ G ...):
// it reads them, places them at the cursor, scrolls them with the text, and drops them when
// the screen is cleared or a program deletes them. This file adds what it lacks:
//   1. A PNG decoder for it (it takes only raw pixels), built on the image crate gpui
//      already pulls in.
//   2. iTerm2's inline images (ESC ] 1337 ; File=... : base64 BEL, what imgcat prints). They
//      are turned into kitty sequences on the way in, so Ghostty stores and scrolls them
//      like any other picture.
//   3. Drawing: each placement Ghostty reports becomes an image over its cells.
//
// The memory caps: Ghostty keeps at most STORE_LIMIT bytes of images per screen (older
// ones go first); one iTerm2 image may send at most ITERM_MAX bytes of base64 and is shrunk
// to at most ITERM_PIXELS pixels (16 MB of colors), so one picture never fills the store.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;

use ghostty_vt::alloc::{Allocator, Bytes};
use ghostty_vt::kitty::graphics::{DecodePng, DecodedImage, ImageFormat, set_png_decoder};
use ghostty_vt::render::{ImageIterator, ImagePlacement, KittyPlacementKind, Snapshot};
use ghostty_vt::{Terminal, error::Result as GhosttyResult};
use gpui::{
    AnyElement, Div, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage,
    Window, canvas, div, img, px,
};
use image::{DynamicImage, Frame, ImageReader, RgbaImage};

/// The most image data Ghostty keeps for one screen of a terminal.
pub const STORE_LIMIT: u64 = 64 * 1024 * 1024;

/// The most base64 text one iTerm2 image may send. A bigger one is dropped.
const ITERM_MAX: usize = 32 * 1024 * 1024;

/// An iTerm2 image is shrunk to this many pixels at most (4 bytes each: 16 MB).
const ITERM_PIXELS: u32 = 4 * 1024 * 1024;

/// Image numbers handed out to iTerm2 images are far above what programs pick.
const FIRST_ID: u32 = 3_000_000_000;

/// How many columns and rows the terminal has and how big one cell is, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
}

// 27.1 Decoding

struct PngDecoder;

impl DecodePng for PngDecoder {
    fn decode_png(&mut self, alloc: &Allocator, data: &[u8]) -> Option<DecodedImage> {
        let rgba = decode(data)?.to_rgba8();
        let (width, height) = rgba.dimensions();

        let mut bytes = Bytes::new_with_alloc(alloc, rgba.as_raw().len()).ok()?;
        bytes.copy_from_slice(rgba.as_raw());
        Some(DecodedImage {
            width,
            height,
            data: bytes,
        })
    }
}

/// Teach Ghostty to read PNG. It keeps the decoder per thread, so every thread that writes
/// to a terminal asks once.
pub fn init() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !DONE.replace(true) {
        let _ = set_png_decoder(Some(Box::new(PngDecoder)));
    }
}

/// Any picture the image crate knows, shrunk to ITERM_PIXELS. None when it can't be read.
fn decode(data: &[u8]) -> Option<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let picture = reader.decode().ok()?;

    let pixels = u64::from(picture.width()) * u64::from(picture.height());
    if pixels <= u64::from(ITERM_PIXELS) {
        return Some(picture);
    }
    // Scale both sides by the same factor so the area lands on the cap.
    let scale = (f64::from(ITERM_PIXELS) / pixels as f64).sqrt();
    let wide = (f64::from(picture.width()) * scale) as u32;
    let high = (f64::from(picture.height()) * scale) as u32;
    Some(picture.thumbnail(wide.max(1), high.max(1)))
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut bits = 0u32;
        for (i, &b) in chunk.iter().enumerate() {
            bits |= u32::from(b) << (16 - 8 * i);
        }
        for i in 0..4 {
            if i <= chunk.len() {
                text.push(BASE64[(bits >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

// 27.2 iTerm2 inline images

/// What the scan is doing with the bytes it sees.
enum Reading {
    /// Ordinary bytes pass through. `held` is the start of ESC ] 1337 ; File= seen so far.
    Plain { held: Vec<u8> },
    /// Inside the image sequence: its bytes so far, until BEL or ESC \.
    Image {
        body: Vec<u8>,
        esc: bool,
        too_big: bool,
    },
}

/// Turns iTerm2 inline images in a program's output into kitty graphics sequences. Every
/// other byte passes through unchanged, even when a sequence is split across reads.
pub struct Rewriter {
    reading: Reading,
    next_id: u32,
}

const OPENING: &[u8] = b"\x1b]1337;File=";

impl Rewriter {
    pub fn new() -> Self {
        Self {
            reading: Reading::Plain { held: Vec::new() },
            next_id: FIRST_ID,
        }
    }

    /// The bytes to give Ghostty in place of `bytes`.
    pub fn rewrite(&mut self, bytes: &[u8], grid: Grid) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;

        while i < bytes.len() {
            match &mut self.reading {
                Reading::Plain { held } if held.is_empty() => {
                    // Everything up to the next ESC is ordinary text.
                    let next_esc = bytes[i..].iter().position(|&b| b == 0x1b);
                    let to = next_esc.map_or(bytes.len(), |p| i + p);
                    out.extend_from_slice(&bytes[i..to]);
                    i = to;
                    if i < bytes.len() {
                        held.push(0x1b);
                        i += 1;
                    }
                }
                Reading::Plain { held } => {
                    let byte = bytes[i];
                    held.push(byte);
                    if OPENING.starts_with(held) {
                        i += 1;
                        if held.len() == OPENING.len() {
                            self.reading = Reading::Image {
                                body: Vec::new(),
                                esc: false,
                                too_big: false,
                            };
                        }
                    } else {
                        // Not ours: give the held bytes back, then look at this one fresh.
                        held.pop();
                        out.append(held);
                    }
                }
                Reading::Image { body, esc, too_big } => {
                    let byte = bytes[i];

                    // A byte no header or base64 body holds (the prompt after a cancelled
                    // imgcat, or an ESC that does not start ESC \) ends the wait. What was
                    // held comes back as text, and this byte is read again as plain.
                    let stray = if *esc {
                        byte != b'\\'
                    } else {
                        byte != 0x07 && byte != 0x1b && !(0x20..0x7f).contains(&byte)
                    };
                    if stray {
                        if !*too_big {
                            out.extend_from_slice(OPENING);
                            out.extend_from_slice(body);
                        }
                        self.reading = Reading::Plain { held: Vec::new() };
                        continue;
                    }
                    i += 1;
                    let ended = match (byte, *esc) {
                        (0x07, _) | (b'\\', true) => true,
                        _ => {
                            *esc = byte == 0x1b;
                            false
                        }
                    };
                    if !ended {
                        if body.len() >= ITERM_MAX {
                            *too_big = true;
                            body.clear();
                        } else if !*too_big {
                            body.push(byte);
                        }
                        continue;
                    }

                    // The ESC of ESC \ went into the body; it is not part of the data.
                    if byte == b'\\' {
                        body.pop();
                    }
                    if !*too_big {
                        let id = self.next_id;
                        if let Some(sequence) = convert(body, grid, id) {
                            out.extend_from_slice(&sequence);
                            self.next_id = self.next_id.checked_add(1).unwrap_or(FIRST_ID);
                        }
                    }
                    self.reading = Reading::Plain { held: Vec::new() };
                }
            }
        }
        out
    }
}

impl Rewriter {
    /// A picture file as a kitty sequence for the terminal to take directly (`aiconsole
    /// image`), with its image number. Windows' pseudo console eats the kitty sequences
    /// (ESC _ G) a program prints, so the app hands them to Ghostty itself. The cursor stays
    /// put: the command prints the picture's lines, so the pseudo console and Ghostty agree
    /// on where the next line is. `cols` and `rows` name the size in cells, either alone
    /// keeping the picture's shape.
    pub fn picture(
        &mut self,
        path: &std::path::Path,
        cols: Option<u32>,
        rows: Option<u32>,
    ) -> Result<(Vec<u8>, u32), String> {
        let cant = |why: std::io::Error| format!("can't read {}: {why}", path.display());
        let size = std::fs::metadata(path).map_err(cant)?.len();
        if size > ITERM_MAX as u64 {
            return Err(format!(
                "{} is bigger than {} MB",
                path.display(),
                ITERM_MAX >> 20
            ));
        }
        let bytes = std::fs::read(path).map_err(cant)?;
        let rgba = decode(&bytes)
            .ok_or("that is not a picture the app can read")?
            .to_rgba8();

        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(FIRST_ID);
        Ok((kitty_sequence(&rgba, cols, rows, id, true), id))
    }
}

/// How one side of an image is asked for: `width=` and `height=` in iTerm2's words.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Auto,
    Cells(u32),
    Pixels(u32),
    Percent(u32),
}

fn side(text: &str) -> Side {
    let number = |digits: &str| digits.parse::<u32>().ok();
    if let Some(n) = text.strip_suffix("px").and_then(number) {
        Side::Pixels(n)
    } else if let Some(n) = text.strip_suffix('%').and_then(number) {
        Side::Percent(n)
    } else {
        number(text).map_or(Side::Auto, Side::Cells)
    }
}

/// One side in pixels, if it was asked for. `whole` is the terminal's size in pixels.
fn pixels_of(side: Side, cell: u32, whole: u32) -> Option<f64> {
    match side {
        Side::Auto => None,
        Side::Cells(n) => Some(f64::from(n * cell)),
        Side::Pixels(n) => Some(f64::from(n)),
        Side::Percent(n) => Some(f64::from(whole) * f64::from(n) / 100.),
    }
}

/// The size in cells a picture is drawn at: (columns, rows), either one left to Ghostty to
/// work out from the picture's shape. `size` is the picture's own size in pixels.
fn cells_for(
    width: Side,
    height: Side,
    keep_shape: bool,
    size: (u32, u32),
    grid: Grid,
) -> (Option<u32>, Option<u32>) {
    let wide = pixels_of(width, grid.cell_w, grid.cols * grid.cell_w);
    let tall = pixels_of(height, grid.cell_h, grid.rows * grid.cell_h);
    let cols = |pixels: f64| (pixels / f64::from(grid.cell_w)).round().max(1.) as u32;
    let rows = |pixels: f64| (pixels / f64::from(grid.cell_h)).round().max(1.) as u32;

    match (wide, tall) {
        (Some(w), Some(h)) if keep_shape => {
            // Fit inside both, so only the side that runs out first is named.
            let shape = f64::from(size.0) / f64::from(size.1.max(1));
            if w / shape.max(0.001) <= h {
                (Some(cols(w)), None)
            } else {
                (None, Some(rows(h)))
            }
        }
        (Some(w), Some(h)) => (Some(cols(w)), Some(rows(h))),
        (Some(w), None) => (Some(cols(w)), None),
        (None, Some(h)) => (None, Some(rows(h))),
        // No size asked for: its own size, but never wider than the terminal.
        (None, None) if size.0 > grid.cols * grid.cell_w => (Some(grid.cols), None),
        (None, None) => (None, None),
    }
}

/// One whole `File=name=..;inline=1:base64` payload as a kitty sequence, in chunks of 4096
/// base64 letters. None when it is a download (inline is not 1) or not a picture.
fn convert(body: &[u8], grid: Grid, id: u32) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(body).ok()?;
    let (args, data) = text.split_once(':')?;

    let mut inline = false;
    let (mut width, mut height) = (Side::Auto, Side::Auto);
    let mut keep_shape = true;
    for pair in args.split(';') {
        match pair.split_once('=') {
            Some(("inline", "1")) => inline = true,
            Some(("width", value)) => width = side(value),
            Some(("height", value)) => height = side(value),
            Some(("preserveAspectRatio", "0")) => keep_shape = false,
            _ => {}
        }
    }
    if !inline || grid.cell_w == 0 || grid.cell_h == 0 {
        return None;
    }

    let bytes = crate::browser::base64_decode(data)?;
    let rgba = decode(&bytes)?.to_rgba8();
    let (cols, rows) = cells_for(width, height, keep_shape, rgba.dimensions(), grid);
    Some(kitty_sequence(&rgba, cols, rows, id, false))
}

/// Transmit and show a picture (a=T) as raw colors, with no reply (q=2).
fn kitty_sequence(
    picture: &RgbaImage,
    cols: Option<u32>,
    rows: Option<u32>,
    id: u32,
    stay: bool,
) -> Vec<u8> {
    let (w, h) = picture.dimensions();
    let mut first = format!("a=T,f=32,s={w},v={h},i={id},q=2");
    if let Some(cols) = cols {
        first.push_str(&format!(",c={cols}"));
    }
    if let Some(rows) = rows {
        first.push_str(&format!(",r={rows}"));
    }
    // C=1 leaves the cursor where it was, for a picture whose lines the caller prints itself.
    if stay {
        first.push_str(",C=1");
    }

    let text = base64_encode(picture.as_raw());
    let chunks: Vec<&str> = text
        .as_bytes()
        .chunks(4096)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect();
    let mut out = Vec::with_capacity(text.len() + chunks.len() * 16 + 64);
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        let control = match index {
            0 => format!("{first},m={more}"),
            _ => format!("q=2,m={more}"),
        };
        out.extend_from_slice(format!("\x1b_G{control};{chunk}\x1b\\").as_bytes());
    }
    out
}

// 27.3 Drawing

/// The width of one letter as drawn, set at every draw (the pictures' cells are drawn in it).
static CELL_WIDTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_cell_width(width: f32) {
    CELL_WIDTH.store(width.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

pub fn cell_width() -> f32 {
    f32::from_bits(CELL_WIDTH.load(std::sync::atomic::Ordering::Relaxed))
}

/// A picture already turned into colors: its generation, the colors and its pixel size.
type Made = (u64, Arc<RenderImage>, (u32, u32));

/// One picture on screen: where Ghostty put it and the colors to draw.
struct Placed {
    at: ImagePlacement,
    colors: Arc<RenderImage>,
    size: (u32, u32),
}

/// What a terminal shows of its pictures, read from the same snapshot as its text.
pub struct Pictures {
    iter: Option<ImageIterator>,
    placed: Vec<Placed>,
    /// The colors made for each image id, with the image's generation (it changes when the
    /// program sends the picture again).
    made: HashMap<u32, Made>,
    /// Images no longer shown. gpui keeps their textures until told to drop them, which
    /// only a paint can do.
    gone: Rc<RefCell<Vec<Arc<RenderImage>>>>,
}

impl Pictures {
    pub fn new() -> Self {
        Self {
            iter: ImageIterator::new().ok(),
            placed: Vec::new(),
            made: HashMap::new(),
            gone: Rc::default(),
        }
    }

    /// Read the placements of a snapshot, and the colors of images that are new.
    pub fn read(&mut self, snapshot: &Snapshot<'_>, terminal: &Terminal) {
        let _ = self.try_read(snapshot, terminal);
    }

    fn try_read(&mut self, snapshot: &Snapshot<'_>, terminal: &Terminal) -> GhosttyResult<()> {
        self.placed.clear();
        let Some(iter) = self.iter.as_mut() else {
            return Ok(());
        };

        let mut found = Vec::new();
        let mut walk = iter.update(snapshot)?;
        while let Some(next) = walk.next() {
            if let Ok(at) = next
                && at.kind != KittyPlacementKind::Virtual
            {
                found.push(at);
            }
        }
        found.sort_by_key(|at| (at.layer, at.z));

        let graphics = terminal.kitty_graphics()?;
        let mut shown = Vec::new();
        for at in found {
            let stale = self
                .made
                .get(&at.image_id)
                .is_none_or(|(generation, ..)| *generation != at.image_generation);
            if stale {
                let Some(image) = graphics.image(at.image_id) else {
                    continue;
                };
                let (w, h) = (image.width()?, image.height()?);
                let Some(colors) = to_render_image(image.format()?, w, h, image.data()?) else {
                    continue;
                };
                let now = (at.image_generation, colors, (w, h));
                if let Some((_, old, _)) = self.made.insert(at.image_id, now) {
                    self.gone.borrow_mut().push(old);
                }
            }
            let Some((_, colors, size)) = self.made.get(&at.image_id) else {
                continue;
            };
            shown.push(at.image_id);
            self.placed.push(Placed {
                at,
                colors: colors.clone(),
                size: *size,
            });
        }

        // An image with no placement left in the rows shown is let go; a program that
        // places it again sends it again, or Ghostty gives it back when it scrolls in.
        let dead: Vec<u32> = self
            .made
            .keys()
            .copied()
            .filter(|id| !shown.contains(id))
            .collect();
        for id in dead {
            if let Some((_, old, _)) = self.made.remove(&id) {
                self.gone.borrow_mut().push(old);
            }
        }
        Ok(())
    }

    /// How many rows of cells a shown picture covers.
    pub fn rows_of(&self, id: u32) -> Option<u32> {
        self.placed
            .iter()
            .find(|placed| placed.at.image_id == id)
            .map(|placed| placed.at.grid_rows)
    }

    /// The pictures as elements over the screen: `pad` is where the text starts inside it,
    /// `cell` the size of one cell as drawn, and `counted` the cell width Ghostty was told
    /// (it is a whole number of pixels, the drawn one is not).
    pub fn views(&self, pad: (f32, f32), cell: (f32, f32), counted: f32) -> Vec<AnyElement> {
        let gone = self.gone.clone();
        let tidy = canvas(
            |_, _, _| {},
            move |_, _, window: &mut Window, _| {
                for old in gone.borrow_mut().drain(..) {
                    let _ = window.drop_image(old);
                }
            },
        );

        // One box the size of the screen holds them all, so a picture that has scrolled
        // half out is cut at the screen's edge and doesn't cover the pane's top line.
        let across = if counted > 0. { cell.0 / counted } else { 1. };
        let mut screen = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden();
        for placed in &self.placed {
            screen = screen.child(view(placed, pad, cell, across));
        }
        vec![
            tidy.absolute().size_full().into_any_element(),
            screen.into_any_element(),
        ]
    }
}

/// One picture: a box the size of the part shown, holding the whole picture stretched so
/// that part lands in it.
fn view(placed: &Placed, pad: (f32, f32), cell: (f32, f32), across: f32) -> AnyElement {
    let at = &placed.at;
    let (x, y) = (
        at.viewport_col as f32 * cell.0,
        at.viewport_row as f32 * cell.1,
    );
    let left = pad.0 + x + at.cell_offset_x as f32 * across;
    let top = pad.1 + y + at.cell_offset_y as f32;
    let (wide, tall) = (at.pixel_width as f32 * across, at.pixel_height as f32);

    let (scale_x, scale_y) = (
        wide / at.source_width.max(1) as f32,
        tall / at.source_height.max(1) as f32,
    );
    let whole = img(placed.colors.clone())
        .object_fit(ObjectFit::Fill)
        .absolute()
        .left(px(-(at.source_x as f32) * scale_x))
        .top(px(-(at.source_y as f32) * scale_y))
        .w(px(placed.size.0 as f32 * scale_x))
        .h(px(placed.size.1 as f32 * scale_y));

    let frame: Div = div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(wide))
        .h(px(tall))
        .overflow_hidden();
    frame.child(whole).into_any_element()
}

/// Ghostty's pixels as gpui wants them: blue first, four bytes each. None when the bytes
/// are not the size the picture says.
fn to_render_image(format: ImageFormat, w: u32, h: u32, data: &[u8]) -> Option<Arc<RenderImage>> {
    let count = (w as usize).checked_mul(h as usize)?;
    let mut bgra: Vec<u8> = match format {
        ImageFormat::Rgba if data.len() == count * 4 => data.to_vec(),
        ImageFormat::Rgb if data.len() == count * 3 => {
            let (pixels, _) = data.as_chunks::<3>();
            pixels
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect()
        }
        ImageFormat::Gray if data.len() == count => {
            data.iter().flat_map(|&g| [g, g, g, 255]).collect()
        }
        ImageFormat::GrayAlpha if data.len() == count * 2 => {
            let (pixels, _) = data.as_chunks::<2>();
            pixels.iter().flat_map(|&[g, a]| [g, g, g, a]).collect()
        }
        // A PNG Ghostty kept as it came is read here.
        ImageFormat::Png => decode(data)?.to_rgba8().into_raw(),
        _ => return None,
    };
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    for pixel in pixels {
        pixel.swap(0, 2);
    }
    let picture = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(picture)])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ghostty_vt::TerminalOptions;
    use ghostty_vt::render::RenderState;

    const GRID: Grid = Grid {
        cols: 80,
        rows: 24,
        cell_w: 8,
        cell_h: 18,
    };

    /// A solid picture as PNG bytes.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let picture = RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
        let mut bytes = Vec::new();
        picture
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn iterm(png: &[u8], args: &str) -> Vec<u8> {
        format!("\x1b]1337;File={args}:{}\x07", base64_encode(png)).into_bytes()
    }

    fn terminal() -> Terminal {
        init();
        let size = TerminalOptions {
            cols: 80,
            rows: 24,
            ..TerminalOptions::default()
        };
        let mut terminal = Terminal::new(size).unwrap();
        terminal.resize(80, 24, 8, 18).unwrap();
        terminal.set_kitty_image_storage_limit(STORE_LIMIT).unwrap();
        terminal
    }

    /// The placements a terminal shows now.
    fn shown(terminal: &Terminal) -> Vec<ImagePlacement> {
        let mut state = RenderState::new().unwrap();
        let mut pictures = Pictures::new();
        let snapshot = state.update(terminal).unwrap();
        pictures.read(&snapshot, terminal);
        pictures.placed.iter().map(|placed| placed.at).collect()
    }

    #[test]
    fn base64_goes_there_and_back() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"abcd", b"\x00\xff\x10"] {
            let text = base64_encode(data);
            assert_eq!(crate::browser::base64_decode(&text).unwrap(), data);
        }
    }

    #[test]
    fn plain_text_passes_unchanged_however_it_is_split() {
        let text = b"hello \x1b[31mred\x1b[0m \x1b]0;title\x07 and \x1b]133;A\x07 end\x1b";
        for cut in 0..=text.len() {
            let mut rewriter = Rewriter::new();
            let mut out = rewriter.rewrite(&text[..cut], GRID);
            out.extend(rewriter.rewrite(&text[cut..], GRID));
            // The ESC at the very end is held until the next byte, so add one.
            out.extend(rewriter.rewrite(b"x", GRID));
            let mut want = text.to_vec();
            want.push(b'x');
            assert_eq!(out, want, "cut at {cut}");
        }
    }

    #[test]
    fn an_iterm_image_becomes_one_kitty_sequence() {
        let sequence = iterm(&png(16, 9), "name=eC5wbmc=;size=1;inline=1");
        let mut rewriter = Rewriter::new();
        let out = rewriter.rewrite(&[&b"before "[..], &sequence, b" after"].concat(), GRID);
        let text = String::from_utf8(out).unwrap();

        assert!(text.starts_with("before \x1b_Ga=T,f=32,s=16,v=9,i=3000000000,q=2,m=0;"));
        assert!(text.ends_with("\x1b\\ after"));
        assert!(!text.contains("1337"));
    }

    #[test]
    fn a_cancelled_iterm_image_gives_the_output_back() {
        let mut rewriter = Rewriter::new();
        let first = rewriter.rewrite(b"\x1b]1337;File=inline=1:iVBORw0K", GRID);
        let then = rewriter.rewrite(b"^C\r\nPS C:\\> ls\r\n", GRID);
        let all = [first, then].concat();
        assert_eq!(
            all,
            b"\x1b]1337;File=inline=1:iVBORw0K^C\r\nPS C:\\> ls\r\n"
        );

        // The next image still works.
        let sequence = iterm(&png(8, 8), "inline=1");
        assert!(rewriter.rewrite(&sequence, GRID).starts_with(b"\x1b_Ga=T"));
    }

    #[test]
    fn a_wide_picture_is_shrunk_to_the_cap_and_a_small_one_is_not() {
        let area = |w: u32, h: u32| {
            let size = decode(&png(w, h)).unwrap();
            u64::from(size.width()) * u64::from(size.height())
        };
        let cap = u64::from(ITERM_PIXELS);
        // 8 Mpx, wide: it was left as it was (4096 x 2048) before.
        assert!(area(4096, 2048) <= cap, "{}", area(4096, 2048));
        // 40 Mpx: it grew to 20480 x 2048 before.
        assert!(area(20_000, 2000) <= cap, "{}", area(20_000, 2000));
        // Under the cap it is not touched.
        assert_eq!(area(1000, 500), 500_000);
    }

    #[test]
    fn a_split_iterm_image_comes_out_the_same() {
        let sequence = iterm(&png(8, 8), "inline=1");
        let whole = Rewriter::new().rewrite(&sequence, GRID);

        for cut in [1, 5, 13, 14, 30, sequence.len() - 1] {
            let mut rewriter = Rewriter::new();
            let mut out = rewriter.rewrite(&sequence[..cut], GRID);
            out.extend(rewriter.rewrite(&sequence[cut..], GRID));
            assert_eq!(out, whole, "cut at {cut}");
        }
    }

    #[test]
    fn a_download_and_junk_draw_nothing() {
        let mut rewriter = Rewriter::new();
        assert!(
            rewriter
                .rewrite(&iterm(&png(4, 4), "inline=0"), GRID)
                .is_empty()
        );
        assert!(
            rewriter
                .rewrite(b"\x1b]1337;File=inline=1:not an image\x1b\\", GRID)
                .is_empty()
        );
        // And the scan is back to normal afterward.
        assert_eq!(rewriter.rewrite(b"ok", GRID), b"ok");
    }

    #[test]
    fn sizes_are_asked_for_in_iterms_words() {
        let size = (160, 90);
        let ask = |w, h, keep| cells_for(side(w), side(h), keep, size, GRID);

        assert_eq!(ask("auto", "auto", true), (None, None));
        assert_eq!(ask("20", "auto", true), (Some(20), None));
        assert_eq!(ask("auto", "5", true), (None, Some(5)));
        assert_eq!(ask("160px", "auto", true), (Some(20), None));
        assert_eq!(ask("50%", "auto", true), (Some(40), None));
        assert_eq!(ask("20", "5", false), (Some(20), Some(5)));
        // Both asked, shape kept: the side that runs out first rules.
        assert_eq!(ask("40", "2", true), (None, Some(2)));
        // Wider than the terminal on its own: it is held to the terminal's width.
        assert_eq!(
            cells_for(Side::Auto, Side::Auto, true, (2000, 100), GRID),
            (Some(80), None)
        );
    }

    #[test]
    fn kitty_and_iterm_pictures_land_on_the_screen_and_go_when_deleted() {
        let mut terminal = terminal();
        let mut rewriter = Rewriter::new();

        // kitty: a PNG sent in two chunks, shown over 10 by 3 cells.
        let text = base64_encode(&png(40, 20));
        let (a, b) = text.split_at(8);
        terminal.vt_write(format!("\x1b_Ga=T,f=100,i=7,c=10,r=3,q=2,m=1;{a}\x1b\\").as_bytes());
        terminal.vt_write(format!("\x1b_Gm=0;{b}\x1b\\").as_bytes());
        let at = shown(&terminal);
        assert_eq!(at.len(), 1);
        assert_eq!(
            (at[0].image_id, at[0].grid_cols, at[0].grid_rows),
            (7, 10, 3)
        );

        // iTerm2: 20 cells wide, drawn under the kitty one on the next lines.
        terminal.vt_write(b"\r\n");
        let bytes = rewriter.rewrite(&iterm(&png(40, 20), "width=20;inline=1"), GRID);
        terminal.vt_write(&bytes);
        let at = shown(&terminal);
        assert_eq!(at.len(), 2);
        let inline = at
            .iter()
            .find(|placed| placed.image_id >= FIRST_ID)
            .unwrap();
        assert_eq!(inline.grid_cols, 20);

        // Deleting every picture takes both away.
        terminal.vt_write(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        assert!(shown(&terminal).is_empty());
    }

    #[test]
    fn pictures_scroll_with_the_text_and_clearing_the_screen_removes_them() {
        let mut terminal = terminal();
        terminal.vt_write(b"\x1b_Ga=T,f=100,c=4,r=2,q=2;");
        terminal.vt_write(base64_encode(&png(8, 8)).as_bytes());
        terminal.vt_write(b"\x1b\\");
        let row = shown(&terminal)[0].viewport_row;

        terminal.vt_write(b"\r\nline\r\nline\r\n");
        let moved = shown(&terminal)[0].viewport_row;
        assert_eq!(row, 0);
        assert_eq!(
            moved, 0,
            "the image is still at the top while the screen has room"
        );

        // Print until the picture has scrolled up out of the rows.
        for _ in 0..40 {
            terminal.vt_write(b"line\r\n");
        }
        assert!(shown(&terminal).is_empty(), "scrolled away");

        terminal.vt_write(b"\x1b_Ga=T,f=100,c=4,r=2,q=2;");
        terminal.vt_write(base64_encode(&png(8, 8)).as_bytes());
        terminal.vt_write(b"\x1b\\");
        assert_eq!(shown(&terminal).len(), 1);
        terminal.vt_write(b"\x1b[2J\x1b[H");
        assert!(shown(&terminal).is_empty(), "cleared");
    }

    #[test]
    fn a_picture_from_a_file_leaves_the_cursor_and_says_how_many_rows_it_covers() {
        let dir = std::env::temp_dir().join(format!("aic-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.png");
        std::fs::write(&file, png(40, 20)).unwrap();

        let mut terminal = terminal();
        let (bytes, id) = Rewriter::new().picture(&file, Some(10), None).unwrap();
        let cursor = terminal.cursor_y().unwrap();
        terminal.vt_write(&bytes);

        // 10 cells of 8 pixels is 80 wide, so 40 high: three rows of 18.
        let at = shown(&terminal);
        assert_eq!(
            (at[0].image_id, at[0].grid_cols, at[0].grid_rows),
            (id, 10, 3)
        );
        assert_eq!(
            terminal.cursor_y().unwrap(),
            cursor,
            "the cursor did not move down"
        );
        assert!(
            Rewriter::new()
                .picture(&dir.join("missing.png"), None, None)
                .is_err()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn colors_become_blue_first_and_wrong_sizes_are_refused() {
        let rgba = [10u8, 20, 30, 255];
        let made = to_render_image(ImageFormat::Rgba, 1, 1, &rgba).unwrap();
        assert_eq!(made.as_bytes(0).unwrap(), [30, 20, 10, 255]);

        let made = to_render_image(ImageFormat::Rgb, 1, 1, &[10, 20, 30]).unwrap();
        assert_eq!(made.as_bytes(0).unwrap(), [30, 20, 10, 255]);
        assert!(to_render_image(ImageFormat::Rgba, 2, 2, &rgba).is_none());
    }
}
