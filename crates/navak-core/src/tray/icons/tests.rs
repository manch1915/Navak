use std::collections::HashSet;

use super::*;

/// A minimal `.ico` reader, written from the format description rather than
/// from the encoder, so a mistake in one does not hide in the other.
fn decode_ico(bytes: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    assert_eq!(u16_at(0), 0, "reserved");
    assert_eq!(u16_at(2), 1, "type must be icon");
    let count = usize::from(u16_at(4));
    (0..count)
        .map(|index| {
            let entry = 6 + index * 16;
            let width = u32::from(bytes[entry]);
            let height = u32::from(bytes[entry + 1]);
            assert_eq!(width, height);
            assert_eq!(u16_at(entry + 6), 32, "bits per pixel in the entry");
            let len = u32_at(entry + 8) as usize;
            let offset = u32_at(entry + 12) as usize;
            assert!(offset + len <= bytes.len(), "entry runs past the file");
            let body = &bytes[offset..offset + len];
            let b32 = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
            assert_eq!(b32(0), 40, "BITMAPINFOHEADER");
            assert_eq!(b32(4), width);
            assert_eq!(b32(8), width * 2, "XOR and AND halves");
            assert_eq!(u16::from_le_bytes([body[14], body[15]]), 32);
            let side = width as usize;
            let mask_row = side.div_ceil(32) * 4;
            assert_eq!(len, 40 + side * side * 4 + mask_row * side);
            let mut rgba = vec![0u8; side * side * 4];
            for file_row in 0..side {
                let row = side - 1 - file_row;
                for col in 0..side {
                    let src = 40 + (file_row * side + col) * 4;
                    let dst = (row * side + col) * 4;
                    rgba[dst] = body[src + 2];
                    rgba[dst + 1] = body[src + 1];
                    rgba[dst + 2] = body[src];
                    rgba[dst + 3] = body[src + 3];
                    let mask = 40 + side * side * 4 + file_row * mask_row;
                    let transparent = body[mask + col / 8] & (0x80 >> (col % 8)) != 0;
                    assert_eq!(transparent, body[src + 3] == 0, "AND mask at {col},{row}");
                }
            }
            (width, rgba)
        })
        .collect()
}

fn alpha(image: &IconImage) -> impl Iterator<Item = u8> + '_ {
    image.rgba().as_chunks::<4>().0.iter().map(|px| px[3])
}

fn has_colour(image: &IconImage, colour: Rgb) -> bool {
    image
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] == 255 && (px[0], px[1], px[2]) == (colour.0, colour.1, colour.2))
}

#[test]
fn every_state_has_every_size_for_both_taskbars() {
    for spec in IconSpec::all() {
        for taskbar in Taskbar::ALL {
            let set = render_all_sizes(spec, taskbar);
            let sizes: Vec<u32> = set.iter().map(IconImage::side).collect();
            assert_eq!(sizes, [16, 20, 24, 32], "{spec:?} {taskbar:?}");
            for image in &set {
                let side = image.side() as usize;
                assert_eq!(image.rgba().len(), side * side * 4);
                // Solid enough to see: an eighth of the square is drawn at
                // the starting mark's opacity or more.
                let drawn = alpha(image).filter(|a| *a >= 100).count();
                assert!(drawn * 8 >= side * side, "{spec:?} {side}px is too faint");
                assert!(
                    alpha(image).any(|a| a == 0),
                    "{spec:?} {side}px has no background"
                );
                // The top-left corner is background in every icon.
                assert_eq!(image.rgba()[3], 0);
            }
        }
    }
}

#[test]
fn the_set_covers_one_through_nine_and_nine_plus() {
    let badges: Vec<Option<Badge>> = IconSpec::all()
        .filter(|spec| spec.glyph == Glyph::Waiting)
        .map(|spec| spec.badge)
        .collect();
    assert_eq!(badges.len(), 10);
    assert!(badges.contains(&Some(Badge::Digit(1))));
    assert!(badges.contains(&Some(Badge::Digit(9))));
    assert!(badges.contains(&Some(Badge::NinePlus)));
    assert_eq!(IconSpec::all().count(), 14);
}

#[test]
fn every_counter_is_a_different_picture_at_every_size() {
    for size in IconSize::ALL {
        for taskbar in Taskbar::ALL {
            let pictures: HashSet<Vec<u8>> = Badge::all()
                .map(|badge| {
                    let spec = IconSpec {
                        glyph: Glyph::Waiting,
                        badge: Some(badge),
                    };
                    render(spec, taskbar, size).into_rgba()
                })
                .collect();
            assert_eq!(pictures.len(), 10, "{size:?} {taskbar:?}");
        }
    }
}

#[test]
fn every_state_looks_different() {
    for size in IconSize::ALL {
        let pictures: HashSet<Vec<u8>> = IconSpec::all()
            .map(|spec| render(spec, Taskbar::Dark, size).into_rgba())
            .collect();
        assert_eq!(pictures.len(), IconSpec::all().count(), "{size:?}");
    }
}

#[test]
fn the_mark_follows_the_taskbar() {
    let spec = IconSpec {
        glyph: Glyph::Idle,
        badge: None,
    };
    for size in IconSize::ALL {
        let dark = render(spec, Taskbar::Dark, size);
        let light = render(spec, Taskbar::Light, size);
        assert!(has_colour(&dark, Taskbar::Dark.foreground()));
        assert!(!has_colour(&dark, Taskbar::Light.foreground()));
        assert!(has_colour(&light, Taskbar::Light.foreground()));
        assert!(!has_colour(&light, Taskbar::Dark.foreground()));
        // Same shape, different ink.
        assert!(alpha(&dark).eq(alpha(&light)));
    }
}

#[test]
fn badges_and_dots_carry_their_colours() {
    for size in IconSize::ALL {
        let draw = |glyph, badge| render(IconSpec { glyph, badge }, Taskbar::Light, size);
        assert!(has_colour(&draw(Glyph::Working, None), WORKING));
        let waiting = draw(Glyph::Waiting, Some(Badge::NinePlus));
        assert!(has_colour(&waiting, WAITING));
        assert!(has_colour(&waiting, BADGE_TEXT));
        let error = draw(Glyph::Error, None);
        assert!(has_colour(&error, ERROR));
        assert!(has_colour(&error, BADGE_TEXT));
        assert!(!has_colour(&draw(Glyph::Idle, None), WAITING));
    }
}

#[test]
fn the_starting_mark_is_dimmed() {
    for size in IconSize::ALL {
        let idle = render(
            IconSpec {
                glyph: Glyph::Idle,
                badge: None,
            },
            Taskbar::Dark,
            size,
        );
        let starting = render(
            IconSpec {
                glyph: Glyph::Starting,
                badge: None,
            },
            Taskbar::Dark,
            size,
        );
        assert!(alpha(&idle).any(|a| a == 255));
        assert!(alpha(&starting).all(|a| a < 128));
    }
}

#[test]
fn the_ico_file_decodes_back_to_the_same_pixels() {
    for spec in IconSpec::all() {
        for taskbar in Taskbar::ALL {
            let set = render_all_sizes(spec, taskbar);
            let decoded = decode_ico(&encode_ico(&set));
            assert_eq!(decoded.len(), 4);
            for (image, (side, rgba)) in set.iter().zip(&decoded) {
                assert_eq!(image.side(), *side);
                assert_eq!(
                    image.rgba(),
                    rgba.as_slice(),
                    "{spec:?} {taskbar:?} {side}px"
                );
            }
        }
    }
}

#[test]
fn drawing_is_deterministic() {
    let spec = IconSpec {
        glyph: Glyph::Waiting,
        badge: Some(Badge::Digit(3)),
    };
    assert_eq!(
        render(spec, Taskbar::Dark, IconSize::S20),
        render(spec, Taskbar::Dark, IconSize::S20)
    );
}

#[test]
fn convex_test_handles_both_windings() {
    let cw = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let ccw = [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)];
    assert!(in_convex(0.5, 0.5, &cw));
    assert!(in_convex(0.5, 0.5, &ccw));
    assert!(!in_convex(1.5, 0.5, &cw));
    assert!(!in_convex(1.5, 0.5, &ccw));
}
