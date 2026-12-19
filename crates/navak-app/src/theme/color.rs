//! Colour arithmetic the theme needs at run time: WCAG 2 contrast, the
//! grey with the same luminance, and hex text.
//!
//! The grey keeps the WCAG relative luminance of the colour it replaces, so
//! every contrast ratio of a theme survives the grayscale check unchanged:
//! what stops being distinguishable in grey was only distinguishable by hue.

use gpui_kit::{Hsla, Rgba};

/// WCAG 1.4.3: normal-size text.
pub const TEXT_CONTRAST: f32 = 4.5;
/// WCAG 1.4.11: icons, control outlines and the focus ring.
pub const NON_TEXT_CONTRAST: f32 = 3.0;

fn to_linear(channel: f32) -> f32 {
    if channel <= 0.040_45 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// WCAG 2 relative luminance of a colour, ignoring its alpha.
pub fn luminance(color: Hsla) -> f32 {
    let rgba = Rgba::from(color);
    0.2126 * to_linear(rgba.r) + 0.7152 * to_linear(rgba.g) + 0.0722 * to_linear(rgba.b)
}

/// WCAG 2 contrast ratio of two opaque colours, 1 to 21.
pub fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The neutral grey with the luminance of `color`; alpha is kept.
pub fn grayscale(color: Hsla) -> Hsla {
    // For a grey, r = g = b, so its HSL lightness is that channel value.
    let level = to_srgb(luminance(color)).clamp(0., 1.);
    Hsla {
        h: 0.,
        s: 0.,
        l: level,
        a: color.a,
    }
}

/// `#rrggbb`, or `#rrggbbaa` when the colour is not opaque.
pub fn hex(color: Hsla) -> String {
    let rgba = Rgba::from(color);
    let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
    let (r, g, b, a) = (byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a));
    if a == u8::MAX {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> Hsla {
        match gpui_kit::component::try_parse_color(value) {
            Ok(color) => color,
            Err(error) => panic!("{value}: {error}"),
        }
    }

    #[test]
    fn grey_keeps_the_luminance_and_so_every_contrast() {
        let blue = parse("#3a66b8");
        let red = parse("#f0786f");
        let canvas = parse("#1c1d20");
        for color in [blue, red, canvas] {
            assert!((luminance(grayscale(color)) - luminance(color)).abs() < 0.002);
        }
        let before = contrast(red, canvas);
        let after = contrast(grayscale(red), grayscale(canvas));
        assert!((before - after).abs() < 0.05, "{before} vs {after}");
    }

    #[test]
    fn grey_is_neutral_and_keeps_alpha() {
        let grey = grayscale(parse("#3a66b866"));
        assert_eq!(grey.s, 0.);
        assert!((grey.a - 0x66 as f32 / 255.).abs() < 0.01);
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex(parse("#3a66b8")), "#3a66b8");
        assert_eq!(hex(parse("#3a66b866")), "#3a66b866");
    }
}
