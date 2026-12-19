//! Pixels of the notification-area icon, drawn in code.
//!
//! Every icon comes from the shapes in this file: no image files, nothing
//! with a licence of its own, and a new state or size is a code change with a
//! test. The output is straight (not premultiplied) RGBA, row by row from the
//! top, which is what the Windows icon APIs and `.ico` files take.
//!
//! Microsoft asks for 16 and 32 px notification-area icons and scales
//! between them; 20 and 24 px are drawn too because they are what 125 % and
//! 150 % scaling actually pick, and a scaled 16 px counter turns to mush.

use super::{Badge, Glyph, IconSpec};

/// The colour of the taskbar the icon sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Taskbar {
    /// Light taskbar: the mark is drawn dark.
    Light,
    /// Dark taskbar (the Windows 10 default): the mark is drawn light.
    Dark,
}

impl Taskbar {
    /// Both variants.
    pub const ALL: [Taskbar; 2] = [Taskbar::Light, Taskbar::Dark];

    /// The variant for the answer of "does the taskbar use the light theme".
    pub fn from_light(light: bool) -> Self {
        if light { Self::Light } else { Self::Dark }
    }

    fn foreground(self) -> Rgb {
        match self {
            Self::Light => Rgb(0x1a, 0x1a, 0x1a),
            Self::Dark => Rgb(0xff, 0xff, 0xff),
        }
    }
}

/// A size the icon is drawn at, in pixels per side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IconSize {
    /// 16 px: 100 % scaling.
    S16,
    /// 20 px: 125 % scaling.
    S20,
    /// 24 px: 150 % scaling.
    S24,
    /// 32 px: 200 % scaling.
    S32,
}

impl IconSize {
    /// Every size, smallest first.
    pub const ALL: [IconSize; 4] = [IconSize::S16, IconSize::S20, IconSize::S24, IconSize::S32];

    /// Pixels per side.
    pub fn pixels(self) -> u32 {
        match self {
            Self::S16 => 16,
            Self::S20 => 20,
            Self::S24 => 24,
            Self::S32 => 32,
        }
    }
}

/// One drawn icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    size: IconSize,
    rgba: Vec<u8>,
}

impl IconImage {
    /// The size it was drawn at.
    pub fn size(&self) -> IconSize {
        self.size
    }

    /// Pixels per side.
    pub fn side(&self) -> u32 {
        self.size.pixels()
    }

    /// Straight RGBA, four bytes per pixel, rows from the top.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Takes the pixel buffer out.
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

/// The activity dot.
const WORKING: Rgb = Rgb(0x2f, 0x9e, 0x44);
/// The counter badge: warm, so it reads as "your turn" rather than "broken".
const WAITING: Rgb = Rgb(0xe8, 0x59, 0x0c);
/// The failure badge.
const ERROR: Rgb = Rgb(0xe0, 0x31, 0x31);
/// Text inside a badge: white on both badge colours on both taskbars.
const BADGE_TEXT: Rgb = Rgb(0xff, 0xff, 0xff);
/// Opacity of the mark while the engine starts.
const STARTING_ALPHA: f32 = 0.45;
/// Samples per pixel side for anti-aliasing (16 samples per pixel).
const SUPERSAMPLE: u32 = 4;

/// Draws `spec` for `taskbar` at `size`.
pub fn render(spec: IconSpec, taskbar: Taskbar, size: IconSize) -> IconImage {
    let mut canvas = Canvas::new(size.pixels());
    let fg = taskbar.foreground();
    let mark_alpha = if spec.glyph == Glyph::Starting {
        STARTING_ALPHA
    } else {
        1.0
    };
    canvas.fill(fg, mark_alpha, in_mark);

    match spec.glyph {
        Glyph::Idle | Glyph::Starting => {}
        Glyph::Working => {
            let (cx, cy, r) = (0.80, 0.80, 0.19);
            let gap = canvas.gap();
            canvas.erase(|x, y| in_circle(x, y, cx, cy, r + gap));
            canvas.fill(WORKING, 1.0, |x, y| in_circle(x, y, cx, cy, r));
        }
        Glyph::Waiting => {
            let label = spec.badge.map_or_else(|| "?".to_owned(), Badge::label);
            canvas.badge(WAITING, &label);
        }
        Glyph::Error => canvas.badge(ERROR, "!"),
    }
    IconImage {
        size,
        rgba: canvas.into_rgba(),
    }
}

/// Draws `spec` for `taskbar` at every size, smallest first.
pub fn render_all_sizes(spec: IconSpec, taskbar: Taskbar) -> Vec<IconImage> {
    IconSize::ALL
        .into_iter()
        .map(|size| render(spec, taskbar, size))
        .collect()
}

/// Sides of the application icon in the executables, smallest first: what
/// Explorer, the taskbar and the Start menu pick at 100 to 200 % scaling,
/// plus 256 px for the large views.
pub const APP_ICON_SIDES: [u32; 6] = [16, 20, 24, 32, 48, 256];

/// The plate behind the mark on the application icon: dark enough for a white
/// mark and still visible on a dark taskbar or Explorer window.
const APP_PLATE: Rgb = Rgb(0x1d, 0x3b, 0x5c);
/// The mark on the plate.
const APP_MARK: Rgb = Rgb(0xff, 0xff, 0xff);

/// Draws the application icon (the same navak as the tray icon, white on a
/// rounded plate, so it reads on light and dark backgrounds alike) at `side`
/// pixels. Straight RGBA, rows from the top.
pub fn render_app_icon(side: u32) -> Vec<u8> {
    let mut canvas = Canvas::new(side.max(1));
    // A plate edge inset by a pixel's worth at small sizes keeps the
    // anti-aliased border from being cut by the icon frame.
    let inset = 0.03;
    let radius = 0.2;
    canvas.fill(APP_PLATE, 1.0, |x, y| {
        in_rounded_square(x, y, inset, 1.0 - inset, radius)
    });
    // The mark sits a little high inside the plate, as the hull is heavier
    // than the sails' tips.
    let pad = 0.17;
    let scale = 1.0 - 2.0 * pad;
    canvas.fill(APP_MARK, 1.0, |x, y| {
        in_mark((x - pad) / scale, (y - pad + 0.02) / scale)
    });
    canvas.into_rgba()
}

fn in_rounded_square(x: f32, y: f32, lo: f32, hi: f32, r: f32) -> bool {
    let cx = x.clamp(lo + r, hi - r);
    let cy = y.clamp(lo + r, hi - r);
    (lo..=hi).contains(&x) && (lo..=hi).contains(&y) && in_circle(x, y, cx, cy, r)
}

/// Packs `images` into an `.ico` file: 32-bit BMP entries with an AND mask,
/// the format every Windows version reads (PNG entries need Vista and are
/// only worth it at 256 px).
pub fn encode_ico(images: &[IconImage]) -> Vec<u8> {
    let entries: Vec<IcoEntry<'_>> = images
        .iter()
        .map(|image| IcoEntry::Bitmap {
            side: image.side(),
            rgba: image.rgba(),
        })
        .collect();
    encode_ico_entries(&entries)
}

/// One picture of an `.ico` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IcoEntry<'a> {
    /// Straight RGBA, rows from the top, stored as a 32-bit BMP with an AND
    /// mask. `side` is 1 to 256 and `rgba` holds `side * side * 4` bytes.
    Bitmap {
        /// Pixels per side.
        side: u32,
        /// Straight RGBA, rows from the top.
        rgba: &'a [u8],
    },
    /// A ready PNG file, stored as is (Windows Vista and later read these;
    /// at 256 px it is a few kilobytes instead of a quarter of a megabyte).
    Png {
        /// Pixels per side, 1 to 256.
        side: u32,
        /// The PNG file.
        data: &'a [u8],
    },
}

impl IcoEntry<'_> {
    fn side(&self) -> u32 {
        match *self {
            Self::Bitmap { side, .. } | Self::Png { side, .. } => side,
        }
    }
}

/// Packs `entries` into an `.ico` file, in the order given.
pub fn encode_ico_entries(entries: &[IcoEntry<'_>]) -> Vec<u8> {
    const DIR: usize = 6;
    const ENTRY: usize = 16;
    const INFO: usize = 40;
    let mut out = Vec::new();
    let count = u16::try_from(entries.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // 1 = icon
    out.extend_from_slice(&count.to_le_bytes());

    let bodies: Vec<Vec<u8>> = entries
        .iter()
        .take(usize::from(count))
        .map(|entry| {
            let (side, rgba) = match *entry {
                IcoEntry::Png { data, .. } => return data.to_vec(),
                IcoEntry::Bitmap { side, rgba } => (side as usize, rgba),
            };
            let mask_row = side.div_ceil(32) * 4;
            let xor_len = side * side * 4;
            let and_len = mask_row * side;
            let mut body = Vec::with_capacity(INFO + xor_len + and_len);
            body.extend_from_slice(&(INFO as u32).to_le_bytes());
            body.extend_from_slice(&(side as i32).to_le_bytes());
            // An icon's BMP header counts the XOR and AND halves together.
            body.extend_from_slice(&((side * 2) as i32).to_le_bytes());
            body.extend_from_slice(&1u16.to_le_bytes()); // planes
            body.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
            body.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
            body.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
            body.extend_from_slice(&[0; 16]); // resolution and palette counts
            // BMP rows run from the bottom.
            for row in (0..side).rev() {
                for col in 0..side {
                    let at = (row * side + col) * 4;
                    body.extend_from_slice(&[rgba[at + 2], rgba[at + 1], rgba[at], rgba[at + 3]]);
                }
            }
            for row in (0..side).rev() {
                let mut bits = vec![0u8; mask_row];
                for col in 0..side {
                    if rgba[(row * side + col) * 4 + 3] == 0 {
                        bits[col / 8] |= 0x80 >> (col % 8);
                    }
                }
                body.extend_from_slice(&bits);
            }
            body
        })
        .collect();

    let mut offset = DIR + ENTRY * bodies.len();
    for (entry, body) in entries.iter().zip(&bodies) {
        // The directory keeps one byte per side; 0 stands for 256.
        let side = u8::try_from(entry.side()).unwrap_or(0);
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += body.len();
    }
    for body in bodies {
        out.extend_from_slice(&body);
    }
    out
}

/// The navak: a main sail, a jib and a hull, in unit coordinates (y down).
fn in_mark(x: f32, y: f32) -> bool {
    in_convex(x, y, &[(0.50, 0.08), (0.50, 0.62), (0.14, 0.62)])
        || in_convex(x, y, &[(0.57, 0.22), (0.86, 0.62), (0.57, 0.62)])
        || in_convex(
            x,
            y,
            &[(0.06, 0.69), (0.94, 0.69), (0.77, 0.90), (0.23, 0.90)],
        )
}

fn in_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> bool {
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= r * r
}

/// Whether `(x, y)` is inside the convex polygon `points` (either winding).
fn in_convex(x: f32, y: f32, points: &[(f32, f32)]) -> bool {
    let mut sign = 0.0f32;
    for (i, &(ax, ay)) in points.iter().enumerate() {
        let (bx, by) = points[(i + 1) % points.len()];
        let cross = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
        if cross != 0.0 {
            if sign != 0.0 && cross.signum() != sign {
                return false;
            }
            sign = cross.signum();
        }
    }
    true
}

/// 3×5 bitmap glyphs for the badge, one row per byte, high bit on the left.
fn font(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        '!' => [0b010, 0b010, 0b010, 0b000, 0b010],
        _ => [0b111, 0b001, 0b011, 0b000, 0b010],
    }
}

/// Straight-alpha RGBA in floats, composited with "over".
struct Canvas {
    side: u32,
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(side: u32) -> Self {
        Self {
            side,
            pixels: vec![[0.0; 4]; (side * side) as usize],
        }
    }

    /// One pixel's width in unit coordinates (at least), the gap that keeps a
    /// badge apart from the mark.
    fn gap(&self) -> f32 {
        (self.side as f32 / 16.0).floor().max(1.0) / self.side as f32
    }

    /// Fraction of pixel `(px, py)` inside `shape` (unit coordinates).
    fn coverage(&self, px: u32, py: u32, shape: &impl Fn(f32, f32) -> bool) -> f32 {
        let n = self.side as f32;
        let mut hits = 0u32;
        for sy in 0..SUPERSAMPLE {
            for sx in 0..SUPERSAMPLE {
                let x = (px as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32) / n;
                let y = (py as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32) / n;
                if shape(x, y) {
                    hits += 1;
                }
            }
        }
        hits as f32 / (SUPERSAMPLE * SUPERSAMPLE) as f32
    }

    fn fill(&mut self, color: Rgb, alpha: f32, shape: impl Fn(f32, f32) -> bool) {
        for py in 0..self.side {
            for px in 0..self.side {
                let cover = self.coverage(px, py, &shape);
                if cover > 0.0 {
                    self.blend(px, py, color, alpha * cover);
                }
            }
        }
    }

    fn erase(&mut self, shape: impl Fn(f32, f32) -> bool) {
        for py in 0..self.side {
            for px in 0..self.side {
                let cover = self.coverage(px, py, &shape);
                let at = (py * self.side + px) as usize;
                self.pixels[at][3] *= 1.0 - cover;
            }
        }
    }

    fn blend(&mut self, px: u32, py: u32, color: Rgb, alpha: f32) {
        let at = (py * self.side + px) as usize;
        let [dr, dg, db, da] = self.pixels[at];
        let out_a = alpha + da * (1.0 - alpha);
        if out_a <= 0.0 {
            return;
        }
        let mix =
            |src: u8, dst: f32| (f32::from(src) / 255.0 * alpha + dst * da * (1.0 - alpha)) / out_a;
        self.pixels[at] = [mix(color.0, dr), mix(color.1, dg), mix(color.2, db), out_a];
    }

    /// A pill in the bottom-right corner with `label` in it, cut out of the
    /// mark by a one-pixel gap.
    fn badge(&mut self, color: Rgb, label: &str) {
        let side = self.side;
        // About half the icon: big enough for a legible digit, small enough
        // that the boat stays recognisable next to it. The digit doubles only
        // at 32 px; doubling at 24 px swallowed the mark.
        let height = side / 2 + 1;
        let scale = if side >= 32 { 2 } else { 1 };
        let chars = label.chars().count() as u32;
        let text_w = chars * 3 * scale + chars.saturating_sub(1) * scale;
        let text_h = 5 * scale;
        let width = height.max(text_w + 2 * scale.max(1)).min(side);
        let (x0, y0) = (side - width, side - height);

        let n = side as f32;
        let r = height as f32 / 2.0 / n;
        let left = x0 as f32 / n + r;
        // A pill as wide as it is tall is a circle; rounding can then put
        // `right` a hair left of `left`, which `clamp` would panic on.
        let right = (side as f32 / n - r).max(left);
        let cy = (y0 as f32 + height as f32 / 2.0) / n;
        let pill = move |x: f32, y: f32, grow: f32| {
            let nearest = x.clamp(left, right);
            in_circle(x, y, nearest, cy, r + grow)
        };
        let gap = self.gap();
        self.erase(|x, y| pill(x, y, gap));
        self.fill(color, 1.0, |x, y| pill(x, y, 0.0));

        let tx = x0 + (width - text_w.min(width)) / 2;
        let ty = y0 + (height - text_h.min(height)) / 2;
        for (index, ch) in label.chars().enumerate() {
            let cx = tx + index as u32 * 4 * scale;
            for (row, bits) in font(ch).into_iter().enumerate() {
                for col in 0..3u32 {
                    if bits & (0b100 >> col) == 0 {
                        continue;
                    }
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let (px, py) = (cx + col * scale + dx, ty + row as u32 * scale + dy);
                            if px < side && py < side {
                                self.blend(px, py, BADGE_TEXT, 1.0);
                            }
                        }
                    }
                }
            }
        }
    }

    fn into_rgba(self) -> Vec<u8> {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pixels
            .into_iter()
            .flat_map(|[r, g, b, a]| {
                if byte(a) == 0 {
                    // Fully transparent pixels carry no colour, so the file
                    // and the AND mask agree exactly.
                    [0; 4]
                } else {
                    [byte(r), byte(g), byte(b), byte(a)]
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
