//! Round-trip tests for exporting in-memory pixels through the public API.

use std::io::Cursor;

use navak_core::config::Config;
use navak_desktop::DesktopError;
use navak_desktop::image::{BgraSurface, MAX_SURFACE_BYTES};
use navak_desktop::ports::Frame;
use navak_desktop::scale::{MAX_LONG_EDGE, MAX_PIXELS_CEILING, ScaleLimits, estimated_tokens};
use navak_desktop::tree::Rect;

fn rect(width: i32, height: i32) -> Rect {
    Rect {
        x: -100,
        y: 30,
        width,
        height,
    }
}

type DecodedImage = ((u32, u32), Vec<u8>);

fn decode(bytes: &[u8]) -> Result<DecodedImage, png::DecodingError> {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info()?;
    let len = reader
        .output_buffer_size()
        .ok_or(png::DecodingError::LimitsExceeded)?;
    let mut pixels = vec![0; len];
    let info = reader.next_frame(&mut pixels)?;
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    assert_eq!(pixels.len(), info.buffer_size());
    reader.finish()?;
    Ok(((info.width, info.height), pixels))
}

#[test]
fn crops_before_encoding_and_preserves_each_channel() {
    // 3 × 3 pixels in 15-byte rows. Everything outside the 2 × 2 content is a sentinel.
    let mut bytes = [0xfa; 45];
    bytes[0..8].copy_from_slice(&[30, 20, 10, 0, 60, 50, 40, 1]);
    bytes[15..23].copy_from_slice(&[90, 80, 70, 128, 120, 110, 100, 255]);
    let surface = BgraSurface {
        bytes: &bytes,
        width: 3,
        height: 3,
        stride: 15,
    };
    let content = Rect {
        x: i32::MAX - 1,
        y: i32::MIN,
        ..rect(2, 2)
    };
    let mut png = Vec::new();
    let geometry = surface
        .write_png(content, ScaleLimits::default(), &mut png)
        .unwrap();
    assert_eq!(geometry.source, content);
    assert_eq!(
        decode(&png).unwrap(),
        (
            (2, 2),
            vec![
                10, 20, 30, 0, 40, 50, 60, 1, 70, 80, 90, 128, 100, 110, 120, 255
            ]
        )
    );
}

#[test]
fn shrinking_a_padded_surface_uses_only_content_pixels() {
    // From 2 × 512 to 1 × 256, the sample centres are column 1 of the odd rows.
    let mut pool = vec![0xcc; 26 * 1024];
    let mut expected = Vec::new();
    for y in (1..512).step_by(2) {
        let offset = y * 26 + 4;
        pool[offset..offset + 4].copy_from_slice(&[1, y as u8, 3, 4]);
        expected.extend_from_slice(&[3, y as u8, 1, 4]);
    }
    let surface = BgraSurface {
        width: 6,
        height: 1024,
        stride: 26,
        bytes: &pool,
    };
    let mut png = Vec::new();
    surface
        .write_png(
            rect(2, 512),
            ScaleLimits::new(256, 256 * 256).unwrap(),
            &mut png,
        )
        .unwrap();
    assert_eq!(decode(&png).unwrap(), ((1, 256), expected));
}

#[test]
fn packed_frames_sample_the_pixel_centres_at_default_and_maximum_size() {
    let default = Config::parse("schema_version = 13").unwrap().config.desktop;
    let max = Config::parse(&format!(
        "[desktop]\nlong_edge = {MAX_LONG_EDGE}\nmax_pixels = {MAX_PIXELS_CEILING}"
    ))
    .unwrap()
    .config
    .desktop;
    for ((width, height), limits, expected) in [
        ((1920, 7), &default, (1280, 4)),
        ((6, 2560), &default, (3, 1280)),
        ((5152, 8), &max, (2576, 4)),
    ] {
        let mut bgra = Vec::new();
        for y in 0..height {
            for x in 0..width {
                bgra.extend_from_slice(&[x as u8, y as u8, (x + y) as u8, (x ^ y) as u8]);
            }
        }
        let frame = Frame {
            source: rect(width, height),
            bgra,
        };
        let mut png = Vec::new();
        let geometry = frame.write_png(limits, &mut png).unwrap();
        let (size, pixels) = decode(&png).unwrap();
        assert_eq!(size, expected);
        assert_eq!(geometry.tokens(), estimated_tokens(size.0, size.1));
        let source_edge = width.max(height) as u32;
        let target_edge = size.0.max(size.1);
        let centre = |n| (2 * n + 1) * source_edge / (2 * target_edge);
        for y in 0..size.1 {
            for x in 0..size.0 {
                let (sx, sy) = (centre(x), centre(y));
                let offset = ((y * size.0 + x) * 4) as usize;
                assert_eq!(
                    pixels[offset..offset + 4],
                    [(sx + sy) as u8, sy as u8, sx as u8, (sx ^ sy) as u8]
                );
            }
        }
    }
}

#[test]
fn the_pixel_budget_limits_the_actual_png() {
    let frame = Frame {
        source: rect(1200, 1200),
        bgra: vec![0; 1200 * 1200 * 4],
    };
    let mut png = Vec::new();
    let geometry = frame.write_png(ScaleLimits::default(), &mut png).unwrap();
    assert_eq!(decode(&png).unwrap().0, (1072, 1072));
    assert_eq!(geometry.tokens(), 39 * 39);
}

#[test]
fn rejects_invalid_layouts_without_writing_a_header() {
    let tests: &[(i32, i32, usize, &[u8], Rect)] = &[
        (0, 1, 4, &[0; 4], rect(1, 1)),
        (1, -1, 4, &[], rect(1, 1)),
        (1, 1, 4, &[0; 4], rect(i32::MIN, 1)),
        (1, 1, 4, &[0; 4], rect(1, 0)),
        (2, 2, 8, &[0; 16], rect(3, 1)),
        (2, 2, 8, &[0; 16], rect(1, 3)),
        (2, 2, 7, &[0; 14], rect(1, 1)),
        (2, 2, 9, &[0; 17], rect(1, 1)),
        (2, 2, 9, &[0; 19], rect(1, 1)),
        (
            2,
            2,
            8,
            &[0; 16],
            Rect {
                x: i32::MAX,
                ..rect(2, 1)
            },
        ),
        (
            2,
            2,
            8,
            &[0; 16],
            Rect {
                y: i32::MAX,
                ..rect(1, 2)
            },
        ),
    ];
    for &(width, height, stride, bytes, content) in tests {
        let mut png = Vec::new();
        let result = BgraSurface {
            width,
            height,
            stride,
            bytes,
        }
        .write_png(content, ScaleLimits::default(), &mut png);
        assert!(
            matches!(result, Err(DesktopError::InvalidArgument(_))),
            "{result:?}"
        );
        assert!(png.is_empty());
    }
    for stride in [usize::MAX, MAX_SURFACE_BYTES / 2 + 1] {
        let surface = BgraSurface {
            width: 1,
            height: 2,
            stride,
            bytes: &[],
        };
        let mut png = Vec::new();
        let result = surface.write_png(rect(1, 1), ScaleLimits::default(), &mut png);
        assert!(
            matches!(result, Err(DesktopError::InvalidArgument(message)) if message.contains("byte limit"))
        );
        assert!(png.is_empty());
    }
}

#[test]
fn reports_a_destination_that_cannot_fit_the_png_trailer() {
    let frame = Frame {
        source: rect(1, 1),
        bgra: vec![1, 2, 3, 4],
    };
    let mut png = Vec::new();
    frame.write_png(ScaleLimits::default(), &mut png).unwrap();
    png.pop();
    let error = frame
        .write_png(ScaleLimits::default(), png.as_mut_slice())
        .unwrap_err();
    assert!(matches!(error, DesktopError::ImageEncoding(_)));
}

fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn masks_clipped_overlaps_on_padded_rows_at_coordinate_limits() {
    let left = i32::MAX - 3;
    let top = i32::MIN;
    let content = area(left, top, 4, 3);
    let mut bytes = [0xee; 4 * 23];
    for y in 0..3 {
        for x in 0..4 {
            let offset = y * 23 + x * 4;
            bytes[offset..offset + 4].copy_from_slice(&[11, x as u8, y as u8, 0]);
        }
    }
    let surface = BgraSurface {
        bytes: &bytes,
        width: 5,
        height: 4,
        stride: 23,
    };
    let masks = [
        area(left - 1, top, 3, 2),
        area(left + 1, top + 1, 3, 1),
        area(left + 3, top + 2, 1, 3),
        area(i32::MIN, i32::MAX, 1, 1),
    ];
    let mut png = Vec::new();
    surface
        .write_masked_png(content, ScaleLimits::default(), &masks, &mut png)
        .unwrap();
    let (size, pixels) = decode(&png).unwrap();
    assert_eq!(size, (4, 3));
    for (i, &pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i % 4, i / 4);
        let masked = (y == 0 && x <= 1) || y == 1 || (y == 2 && x == 3);
        assert_eq!(
            pixel,
            if masked {
                [0, 0, 0, 255]
            } else {
                [y as u8, x as u8, 11, 0]
            }
        );
    }
}

#[test]
fn scaled_frame_masks_exactly_the_samples_selected_by_nearest_neighbour() {
    // 513 × 7 becomes 256 × 3. Both axes truncate, and a one-pixel mask can
    // contain one centre or fall between centres.
    let source = area(-500, -60, 513, 7);
    let bgra = [27, 23, 41, 17].repeat(513 * 7);
    let frame = Frame { source, bgra };
    let limits = ScaleLimits::new(256, 256 * 256).unwrap();
    let masks = [
        area(-499, -59, 1, 1),
        area(-498, -60, 1, 7),
        area(-439, -58, 137, 3),
    ];
    let mut png = Vec::new();
    frame.write_masked_png(limits, &masks, &mut png).unwrap();
    let (size, pixels) = decode(&png).unwrap();
    assert_eq!(size, (256, 3));
    for (i, &pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let centre = |v: usize| ((2 * v + 1) * 513 / 512) as i32;
        let x = source.x + centre(i % 256);
        let y = source.y + centre(i / 256);
        let masked = masks.iter().any(|r| r.contains(x, y));
        assert_eq!(
            pixel,
            if masked {
                [0, 0, 0, 255]
            } else {
                [41, 23, 27, 17]
            }
        );
    }
}

#[test]
fn empty_masks_match_ordinary_export_and_debug_omits_pixels() {
    let frame = Frame {
        source: rect(1, 1),
        bgra: vec![210, 211, 212, 0],
    };
    let limits = ScaleLimits::default();
    let mut masked = Vec::new();
    frame.write_masked_png(limits, &[], &mut masked).unwrap();
    let mut plain = Vec::new();
    frame.write_png(limits, &mut plain).unwrap();
    assert_eq!(masked, plain);
    assert_eq!(decode(&masked).unwrap(), ((1, 1), vec![212, 211, 210, 0]));
    let other = Frame {
        source: frame.source,
        bgra: vec![42; 4],
    };
    assert_eq!(format!("{frame:?}"), format!("{other:?}"));
    assert_eq!(format!("{frame:#?}"), format!("{other:#?}"));
}

#[test]
fn malformed_masks_after_valid_masks_fail_before_any_bytes() {
    let frame = Frame {
        source: rect(1, 1),
        bgra: vec![1, 2, 3, 4],
    };
    for invalid in [
        area(0, 0, 0, 1),
        area(0, 0, 1, 0),
        area(0, 0, -1, 1),
        area(0, 0, 1, i32::MIN),
        area(i32::MAX, 0, 2, 1),
        area(0, i32::MAX, 1, 2),
    ] {
        let mut png = Vec::new();
        let result =
            frame.write_masked_png(ScaleLimits::default(), &[frame.source, invalid], &mut png);
        assert!(matches!(result, Err(DesktopError::InvalidArgument(_))));
        assert!(png.is_empty());
    }
}
