//! The application icon in `assets/windows/navak.ico` is drawn by
//! `navak_core::tray::icons`, the same code as the tray icon. This test redraws
//! it and fails when the committed file is stale.
//!
//! After changing the drawing, rewrite the file with
//! `NAVAK_WRITE_APP_ICON=1 cargo test -p navak-core --test app_icon`.

use std::path::PathBuf;

use navak_core::tray::icons::{APP_ICON_SIDES, IcoEntry, encode_ico_entries, render_app_icon};

fn ico_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/windows/navak.ico")
}

fn png(side: u32, rgba: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, side, side);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()?;
    Ok(out)
}

/// Bitmaps up to 48 px (every Windows reads them, and they are small), PNG at
/// 256 px (a quarter of a megabyte as a bitmap).
fn build_ico() -> Result<Vec<u8>, png::EncodingError> {
    let pictures = APP_ICON_SIDES
        .iter()
        .map(|&side| {
            let rgba = render_app_icon(side);
            if side >= 256 {
                Ok((side, png(side, &rgba)?))
            } else {
                Ok((side, rgba))
            }
        })
        .collect::<Result<Vec<(u32, Vec<u8>)>, png::EncodingError>>()?;
    let entries: Vec<IcoEntry<'_>> = pictures
        .iter()
        .map(|(side, bytes)| {
            if *side >= 256 {
                IcoEntry::Png {
                    side: *side,
                    data: bytes,
                }
            } else {
                IcoEntry::Bitmap {
                    side: *side,
                    rgba: bytes,
                }
            }
        })
        .collect();
    Ok(encode_ico_entries(&entries))
}

#[test]
fn committed_app_icon_matches_the_drawing() {
    let fresh = build_ico().expect("encode the icon");
    let path = ico_path();
    if std::env::var_os("NAVAK_WRITE_APP_ICON").is_some() {
        std::fs::write(&path, &fresh).expect("write the icon");
    }
    let committed = std::fs::read(&path).expect("assets/windows/navak.ico is missing");
    assert!(
        committed == fresh,
        "assets/windows/navak.ico is stale: rerun with NAVAK_WRITE_APP_ICON=1"
    );
}

#[test]
fn app_icon_has_every_size_in_its_directory() {
    let ico = build_ico().expect("encode the icon");
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert_eq!(count, APP_ICON_SIDES.len());
    for (index, side) in APP_ICON_SIDES.iter().enumerate() {
        let entry = &ico[6 + index * 16..6 + (index + 1) * 16];
        let stored = if entry[0] == 0 {
            256
        } else {
            u32::from(entry[0])
        };
        assert_eq!(stored, *side);
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        assert!(offset + size <= ico.len());
        if *side == 256 {
            assert_eq!(&ico[offset..offset + 8], b"\x89PNG\r\n\x1a\n");
        }
    }
}

#[test]
fn app_icon_is_opaque_in_the_middle_and_clear_in_the_corners() {
    for side in APP_ICON_SIDES {
        let rgba = render_app_icon(side);
        assert_eq!(rgba.len(), (side * side * 4) as usize);
        let alpha = |x: u32, y: u32| rgba[((y * side + x) * 4 + 3) as usize];
        assert_eq!(alpha(0, 0), 0, "corner of {side} px");
        assert_eq!(alpha(side / 2, side / 2), 255, "middle of {side} px");
    }
}
