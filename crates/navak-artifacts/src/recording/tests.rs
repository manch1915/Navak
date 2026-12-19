use super::*;
use std::fs;

fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&color.repeat((width * height) as usize))
        .unwrap();
    writer.finish().unwrap();
    bytes
}

// No pixels are allocated or supplied. Only the real PNG header can be inspected.
fn header_only(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    drop(
        png::Encoder::new(&mut bytes, width, height)
            .write_header()
            .unwrap(),
    );
    bytes
}

#[test]
fn ten_png_actions_roundtrip_in_order_at_the_original_size() {
    let dir = tempfile::tempdir().unwrap();
    let colors: Vec<[u8; 4]> = (0..10).map(|i| [i * 20, 255 - i, i * 11, 255]).collect();
    let pngs: Vec<_> = colors.iter().map(|&c| png(17, 9, c)).collect();
    let path = save_gif(dir.path(), &pngs).unwrap();
    assert_eq!(path.extension().unwrap(), "gif");
    assert_eq!(
        path.parent().unwrap().canonicalize().unwrap(),
        dir.path().canonicalize().unwrap()
    );
    let original = fs::read(&path).unwrap();
    assert!(original.len() <= MAX_GIF_BYTES);
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut reader = options.read_info(Cursor::new(&original)).unwrap();
    assert_eq!((reader.width(), reader.height()), (17, 9));
    for color in colors {
        let frame = reader.read_next_frame().unwrap().unwrap();
        assert_eq!(
            (frame.width, frame.height, frame.delay),
            (17, 9, FRAME_DELAY_CS)
        );
        assert_eq!(frame.buffer.as_ref(), color.repeat(17 * 9));
    }
    assert!(reader.read_next_frame().unwrap().is_none());
    let second = save_gif(dir.path(), &pngs).unwrap();
    assert_ne!(path, second);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
}

#[test]
fn rejects_dimensions_and_total_pixels_using_only_headers() {
    for (w, h) in [(MAX_EDGE + 1, 1), (MAX_EDGE, MAX_EDGE)] {
        let bad = header_only(w, h);
        assert!(matches!(
            encode(&[bad], MAX_GIF_BYTES),
            Err(RecordingError::Invalid(_))
        ));
    }
    let header = header_only(2048, 2048);
    let too_many = [header.as_slice(); 13];
    assert!(matches!(
        encode(&too_many, MAX_GIF_BYTES),
        Err(RecordingError::Invalid(_))
    ));
}

#[test]
fn rejects_wire_and_frame_limits_before_png_parsing() {
    assert!(matches!(
        encode(&[] as &[&[u8]], MAX_GIF_BYTES),
        Err(RecordingError::Invalid(_))
    ));
    assert!(matches!(
        encode(&[&[] as &[u8]; MAX_FRAMES + 1], MAX_GIF_BYTES),
        Err(RecordingError::Invalid(_))
    ));
    let too_large = vec![0; MAX_PNG_BYTES + 1];
    assert!(matches!(
        encode(&[&too_large], MAX_GIF_BYTES),
        Err(RecordingError::Invalid(_))
    ));
    let batch = vec![&too_large[..MAX_PNG_BYTES]; MAX_INPUT_BYTES / MAX_PNG_BYTES + 1];
    assert!(matches!(
        encode(&batch, MAX_GIF_BYTES),
        Err(RecordingError::Invalid(_))
    ));
}

#[test]
fn corrupt_late_frame_and_different_sizes_publish_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("preview-existing.gif");
    fs::write(&keep, b"old").unwrap();
    let good = png(16, 8, [0, 1, 2, 255]);
    let mut incomplete = good.clone();
    incomplete.truncate(incomplete.len() - 8);
    assert!(save_gif(dir.path(), &[&good, &incomplete]).is_err());
    assert!(matches!(
        save_gif(dir.path(), &[good, png(8, 16, [0, 1, 2, 255])]),
        Err(RecordingError::Invalid(_))
    ));
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    assert_eq!(fs::read(&keep).unwrap(), b"old");
}

#[test]
fn the_output_budget_includes_the_gif_trailer() {
    let frames = [png(8, 8, [99, 20, 40, 0])];
    let full = encode(&frames, MAX_GIF_BYTES).unwrap();
    assert_eq!(full.last(), Some(&0x3b));
    assert!(encode(&frames, full.len() - 1).is_err());
    assert_eq!(encode(&frames, full.len()).unwrap(), full);
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut reader = options.read_info(Cursor::new(full)).unwrap();
    assert_eq!(
        reader.read_next_frame().unwrap().unwrap().buffer.as_ref(),
        [255; 4 * 8 * 8]
    );
}

#[test]
fn withdrawn_owner_drops_prepared_gif_and_can_save_a_later_take() {
    let home = tempfile::tempdir().unwrap();
    let session = home.path().join("recordings").join("session-test");
    let frames = [png(12, 7, [40, 80, 120, 255])];
    assert!(PreparedGif::stage_while(&session, &frames, || false).is_err());
    assert!(!session.exists());
    let prepared = PreparedGif::stage_while(&session, &frames, || true).unwrap();
    assert!(
        session
            .read_dir()
            .unwrap()
            .all(|entry| entry.unwrap().path().extension().unwrap() != "gif")
    );
    drop(prepared);
    assert_eq!(session.read_dir().unwrap().count(), 0);
    let out = PreparedGif::stage_while(&session, &frames, || true)
        .unwrap()
        .publish()
        .unwrap();
    assert_eq!(
        out.parent().unwrap().canonicalize().unwrap(),
        session.canonicalize().unwrap()
    );
    assert_eq!(fs::read(out).unwrap().get(..3), Some(b"GIF".as_slice()));
}
