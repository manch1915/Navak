use std::io::Cursor;

use image::ImageFormat;

use super::*;

fn picture(id: &str, w: u32, h: u32) -> ImageRef {
    ImageRef {
        id: id.to_owned(),
        media_type: "image/png".to_owned(),
        bytes: 1000,
        width: Some(w),
        height: Some(h),
    }
}

fn encoded(format: ImageFormat, w: u32, h: u32) -> String {
    let buffer = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 200]));
    let mut bytes = Cursor::new(Vec::new());
    if let Err(error) = image::DynamicImage::ImageRgb8(buffer).write_to(&mut bytes, format) {
        panic!("cannot encode a test picture: {error}");
    }
    base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
}

fn image_of(w: u32, h: u32) -> Arc<RenderImage> {
    let decoded = Decoded {
        width: w,
        height: h,
        bgra: vec![0; (w * h * 4) as usize],
        peak_raster: 0,
    };
    render_image(decoded).unwrap_or_else(|| panic!("a buffer of the right size"))
}

#[test]
fn thumbnails_keep_proportions_within_the_box_and_never_grow() {
    assert_eq!(thumb_size(Some(4000), Some(3000)), (320., 240.));
    assert_eq!(thumb_size(Some(3000), Some(4000)), (180., 240.));
    assert_eq!(thumb_size(Some(1920), Some(200)), (320., 33.));
    assert_eq!(thumb_size(Some(64), Some(48)), (64., 48.));
    assert_eq!(thumb_size(Some(10_000), Some(1)), (320., 1.));
    assert_eq!(thumb_size(None, Some(10)), THUMB_UNKNOWN);
    assert_eq!(thumb_size(Some(0), Some(0)), THUMB_UNKNOWN);
}

#[test]
fn a_large_picture_is_kept_scaled_down_only() {
    let data = encoded(ImageFormat::Png, 1200, 900);
    let decoded = decode_scaled(&data, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((decoded.width, decoded.height), (320, 240));
    assert_eq!(decoded.bgra.len(), 320 * 240 * 4);
    // A small one keeps its size.
    let data = encoded(ImageFormat::Jpeg, 40, 30);
    let decoded = decode_scaled(&data, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((decoded.width, decoded.height), (40, 30));
}

#[test]
fn pixels_come_out_as_bgra() {
    let buffer = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
    let mut bytes = Cursor::new(Vec::new());
    if let Err(error) =
        image::DynamicImage::ImageRgba8(buffer).write_to(&mut bytes, ImageFormat::Png)
    {
        panic!("{error}");
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
    let decoded = decode_scaled(&data, 10, 10).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(&decoded.bgra[..4], &[30, 20, 10, 255]);
}

#[test]
fn broken_and_foreign_bytes_say_why() {
    assert_eq!(
        decode_scaled("not base64 at all!", 10, 10).err(),
        Some(ImageFailure::Broken)
    );
    // A PNG signature with garbage after it.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[7; 64]);
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    assert_eq!(
        decode_scaled(&data, 10, 10).err(),
        Some(ImageFailure::Broken)
    );
    let bmp = encoded(ImageFormat::Bmp, 4, 4);
    assert_eq!(
        decode_scaled(&bmp, 10, 10).err(),
        Some(ImageFailure::Unsupported)
    );
    let text = base64::engine::general_purpose::STANDARD.encode("plain text");
    assert_eq!(
        decode_scaled(&text, 10, 10).err(),
        Some(ImageFailure::Unsupported)
    );
}

#[test]
fn only_pictures_drawn_last_frame_are_asked_for_one_at_a_time() {
    let mut store = MediaStore::default();
    store.next_frame();
    store.observe(&picture("a", 10, 10), (10, 10));
    store.observe(&picture("b", 10, 10), (10, 10));
    let first = store.to_ask();
    assert!(first.is_some());
    assert_eq!(store.to_ask(), None, "one at a time");
    // The first arrives while still on screen: decoded.
    let first = first.unwrap_or_default();
    store.next_frame();
    store.observe(&picture(&first, 10, 10), (10, 10));
    let (target, ticket) = store.arrived(&first).thumb.unwrap_or_default();
    assert_eq!(target, (10, 10));
    store.decoded(&first, ticket, image_of(10, 10), 400);
    // The other one scrolled away before its turn: not asked for.
    store.next_frame();
    store.next_frame();
    assert_eq!(store.to_ask(), None);
}

#[test]
fn bytes_for_a_picture_that_left_the_screen_are_not_decoded() {
    let mut store = MediaStore::default();
    store.next_frame();
    store.observe(&picture("a", 10, 10), (10, 10));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
    for _ in 0..5 {
        store.next_frame();
    }
    assert_eq!(store.arrived("a"), Decode::default());
    // Drawn again: asked for again.
    store.observe(&picture("a", 10, 10), (10, 10));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
}

#[test]
fn thumbnails_shown_longest_ago_go_first_past_the_limit() {
    let mut store = MediaStore::with_limit(1000);
    for (n, id) in ["a", "b", "c"].into_iter().enumerate() {
        store.next_frame();
        store.observe(&picture(id, 10, 10), (10, 10));
        assert_eq!(store.to_ask().as_deref(), Some(id), "{n}");
        let (_, ticket) = store.arrived(id).thumb.unwrap_or_default();
        store.decoded(id, ticket, image_of(10, 10), 400);
    }
    // 1,200 bytes held: "a", shown longest ago, goes.
    assert_eq!(store.bytes(), 800);
    assert_eq!(store.take_released().len(), 1);
    store.next_frame();
    assert!(matches!(
        store.observe(&picture("a", 10, 10), (10, 10)),
        Thumb::Loading
    ));
    assert!(matches!(
        store.observe(&picture("c", 10, 10), (10, 10)),
        Thumb::Ready(_)
    ));
    assert_eq!(store.counters().2, 1);
}

#[test]
fn a_smaller_shared_limit_lets_the_oldest_go_at_once() {
    let mut store = MediaStore::with_limit(2000);
    for id in ["a", "b", "c"] {
        store.next_frame();
        store.observe(&picture(id, 10, 10), (10, 10));
        let _ = store.to_ask();
        let (_, ticket) = store.arrived(id).thumb.unwrap_or_default();
        store.decoded(id, ticket, image_of(10, 10), 400);
    }
    assert_eq!(store.bytes(), 1200);
    // Another feed opened beside: this one keeps half.
    store.next_frame();
    store.set_limit(500);
    assert_eq!(store.limit(), 500);
    assert_eq!(store.bytes(), 400, "only the newest stays");
    assert_eq!(store.take_released().len(), 2);
}

#[test]
fn failures_show_their_reason() {
    let mut store = MediaStore::default();
    store.next_frame();
    store.observe(&picture("a", 10, 10), (10, 10));
    store.to_ask();
    store.failed("a", None, ImageFailure::TooLarge);
    assert!(matches!(
        store.observe(&picture("a", 10, 10), (10, 10)),
        Thumb::Failed(ImageFailure::TooLarge)
    ));
    // A picture the engine never had bytes of fails without asking.
    let mut empty = picture("b", 10, 10);
    empty.bytes = 0;
    assert!(matches!(
        store.observe(&empty, (10, 10)),
        Thumb::Failed(ImageFailure::Missing)
    ));
}

#[test]
fn the_large_view_lets_its_copy_go_when_closed() {
    let mut store = MediaStore::default();
    assert!(store.open(picture("a", 4000, 3000), (1000, 750)));
    let (_, ticket) = store.arrived("a").viewer.unwrap_or_default();
    store.viewer_decoded("a", ticket, image_of(4, 3));
    assert!(matches!(
        store.viewer().map(|v| &v.state),
        Some(Thumb::Ready(_))
    ));
    store.close();
    assert!(store.viewer().is_none());
    assert_eq!(store.take_released().len(), 1);
}

/// A PNG header claiming `w`×`h` pixels, with no pixels after it.
fn png_header(w: u32, h: u32) -> String {
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    base64::engine::general_purpose::STANDARD.encode(png)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn a_picture_too_large_to_decode_within_the_budget_is_refused_by_its_header() {
    // 12000×12000 would be 576 MB as RGBA: refused before any pixel.
    assert_eq!(
        decode_scaled(&png_header(12_000, 12_000), 320, 240).err(),
        Some(ImageFailure::TooLarge)
    );
}

#[test]
fn a_large_photo_never_holds_its_full_raster() {
    let photo = encoded(ImageFormat::Jpeg, 2000, 1500);
    let decoded = decode_scaled(&photo, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(decoded.width.abs_diff(320) <= 1 && decoded.height == 240);
    // The full raster would be 9 MB as RGB; the decoder works at 1/4.
    assert!(
        decoded.peak_raster <= 1 << 20,
        "{} bytes",
        decoded.peak_raster
    );
    let screenshot = encoded(ImageFormat::Png, 2400, 1800);
    let decoded = decode_scaled(&screenshot, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(decoded.width.abs_diff(320) <= 1 && decoded.height == 240);
    assert!(
        decoded.peak_raster <= 2 << 20,
        "{} bytes",
        decoded.peak_raster
    );
}

#[test]
fn a_late_decode_for_a_closed_view_does_not_land_in_a_new_one() {
    let mut store = MediaStore::default();
    store.open(picture("a", 4000, 3000), (1000, 750));
    let (_, first) = store.arrived("a").viewer.unwrap_or_default();
    // Closed and opened again before the first decode ended.
    store.close();
    assert!(
        store.open(picture("a", 4000, 3000), (1000, 750)),
        "asked for again"
    );
    assert!(!store.still_wanted("a", first));
    store.viewer_decoded("a", first, image_of(4, 3));
    assert!(
        matches!(store.viewer().map(|v| &v.state), Some(Thumb::Loading)),
        "the first request's picture does not count for the second"
    );
}

#[test]
fn pictures_that_left_the_screen_are_forgotten() {
    let mut store = MediaStore::default();
    for n in 0..5_000 {
        store.next_frame();
        let mut gone = picture(&format!("p{n}"), 10, 10);
        gone.bytes = 0;
        store.observe(&gone, (10, 10));
    }
    assert!(store.held_count() <= 1_000, "{} held", store.held_count());
}

#[test]
fn a_thumbnail_drawn_at_a_new_scale_is_decoded_again_at_that_size() {
    let mut store = MediaStore::default();
    store.next_frame();
    store.observe(&picture("a", 4000, 3000), (320, 240));
    store.to_ask();
    let (_, ticket) = store.arrived("a").thumb.unwrap_or_default();
    store.decoded("a", ticket, image_of(320, 240), 320 * 240 * 4);
    // The window moved to a screen at twice the scale.
    store.next_frame();
    assert!(
        matches!(
            store.observe(&picture("a", 4000, 3000), (640, 480)),
            Thumb::Ready(_)
        ),
        "the old copy paints meanwhile"
    );
    assert_eq!(store.to_ask().as_deref(), Some("a"));
}

#[test]
fn base64_decoded_in_its_own_buffer_matches_the_plain_decoding() {
    for len in [0, 1, 2, 3, 48 << 10, (48 << 10) + 1, 200_001] {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let text = base64::engine::general_purpose::STANDARD.encode(&bytes);
        assert_eq!(from_base64_in_place(text).ok(), Some(bytes), "{len}");
    }
    assert_eq!(
        from_base64_in_place("not base64!".to_owned()),
        Err(ImageFailure::Broken)
    );
}

fn raw(format: ImageFormat, w: u32, h: u32) -> Vec<u8> {
    from_base64(&encoded(format, w, h)).unwrap_or_else(|e| panic!("{e:?}"))
}

/// A folder for the files of one test, removed with it.
fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"))
}

/// The session the files of a test belong to.
const SESSION: &str = "s1";

/// The stores of an engine whose data directory is `dir`.
fn stores(dir: &tempfile::TempDir) -> ImageStores {
    ImageStores::under(dir.path())
}

/// Where the engine's cache keeps `name` for [`SESSION`].
fn stored(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    dir.path().join(file::FEED_IMAGES).join(SESSION).join(name)
}

/// Writes `bytes` to `path`, making its folders.
fn put(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(path, bytes).unwrap_or_else(|e| panic!("{e}"));
}

/// Writes `name` into the cache folder of [`SESSION`].
fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = stored(dir, name);
    put(&path, bytes);
    path
}

/// Reads `path` as the window does for [`SESSION`].
fn scale_at(
    dir: &tempfile::TempDir,
    path: &std::path::Path,
    bytes: u64,
    w: u32,
    h: u32,
) -> Result<Decoded, FileFailure> {
    scale_file(path, bytes, &stores(dir), SESSION, w, h)
}

#[test]
fn a_picture_read_from_disk_matches_the_one_read_from_bytes() {
    let dir = folder();
    for (format, w, h, name) in [
        (ImageFormat::Png, 1200, 900, "a.png"),
        (ImageFormat::Jpeg, 2000, 1500, "b.jpg"),
        (ImageFormat::Gif, 300, 200, "c.gif"),
    ] {
        let bytes = raw(format, w, h);
        // The name says nothing: the content does.
        let path = write(&dir, &format!("{name}.bin"), &bytes);
        let from_file = scale_at(&dir, &path, bytes.len() as u64, 320, 240)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let from_bytes = scale_bytes(&bytes, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(
            (from_file.width, from_file.height),
            (from_bytes.width, from_bytes.height),
            "{name}"
        );
        assert!(from_file.bgra == from_bytes.bgra, "{name}: other pixels");
    }
}

#[test]
fn a_file_larger_than_the_engine_sends_is_not_read() {
    let dir = folder();
    let big = vec![0u8; (file::MAX_FILE_BYTES + 1) as usize];
    let path = write(&dir, "big.png", &big);
    assert_eq!(
        scale_at(&dir, &path, big.len() as u64, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::TooLarge))
    );
    // The engine says it is small: the file says otherwise.
    assert_eq!(
        scale_at(&dir, &path, 100, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::TooLarge))
    );
}

#[test]
fn only_a_regular_local_file_is_opened() {
    let dir = folder();
    let not_file = |path: &std::path::Path| {
        assert_eq!(
            scale_at(&dir, path, 10, 10, 10).err(),
            Some(FileFailure::Picture(ImageFailure::Failed)),
            "{}",
            path.display()
        );
    };
    // A folder.
    not_file(dir.path());
    // A relative path, a pipe, a device, a share, a way out of a folder.
    not_file(std::path::Path::new("a.png"));
    not_file(std::path::Path::new(r"\\.\pipe\navak-engine"));
    not_file(std::path::Path::new(r"\\?\GLOBALROOT\Device\Null"));
    not_file(std::path::Path::new(r"\\server\share\a.png"));
    let up = dir.path().join("..").join("a.png");
    not_file(&up);
}

#[test]
fn a_missing_file_is_gone_and_worth_asking_again() {
    let dir = folder();
    let path = stored(&dir, "gone.png");
    assert_eq!(
        scale_at(&dir, &path, 10, 10, 10).err(),
        Some(FileFailure::Gone)
    );
}

#[test]
fn a_file_of_another_size_than_the_engine_said_is_refused() {
    let dir = folder();
    let bytes = raw(ImageFormat::Png, 20, 20);
    let path = write(&dir, "a.png", &bytes);
    assert_eq!(
        scale_at(&dir, &path, bytes.len() as u64 - 1, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Broken))
    );
}

#[test]
fn garbage_on_disk_says_why() {
    let dir = folder();
    let text = b"plain text, not a picture";
    let path = write(&dir, "a.png", text);
    assert_eq!(
        scale_at(&dir, &path, text.len() as u64, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Unsupported))
    );
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[7; 64]);
    let path = write(&dir, "b.png", &png);
    assert_eq!(
        scale_at(&dir, &path, png.len() as u64, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Broken))
    );
    let path = write(&dir, "empty.png", b"");
    assert_eq!(
        scale_at(&dir, &path, 0, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Unsupported))
    );
}

#[test]
fn a_file_gone_is_asked_for_again_exactly_once() {
    let mut store = MediaStore::default();
    store.next_frame();
    store.observe(&picture("a", 10, 10), (10, 10));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
    let (_, ticket) = store.arrived("a").thumb.unwrap_or_default();
    // The file was gone: the work waits and the picture goes out again
    // first, while the thumbnail still loads.
    assert!(store.file_gone("a", &[ticket]));
    assert!(store.wants_frame());
    store.next_frame();
    assert!(matches!(
        store.observe(&picture("a", 10, 10), (10, 10)),
        Thumb::Loading
    ));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
    assert_eq!(store.to_ask(), None, "once");
    // The answer comes: decoded with the same ticket.
    let again = store.arrived("a").thumb.map(|(_, t)| t);
    assert_eq!(again, Some(ticket));
    // Gone a second time: no more asking.
    assert!(!store.file_gone("a", &[ticket]));
    store.failed("a", Some(ticket), ImageFailure::Missing);
    assert!(matches!(
        store.observe(&picture("a", 10, 10), (10, 10)),
        Thumb::Failed(ImageFailure::Missing)
    ));
    store.next_frame();
    assert_eq!(store.to_ask(), None);
    // The user opens it: asked for again, with one more chance.
    assert!(store.open(picture("a", 10, 10), (100, 100)));
    let (_, viewer) = store.arrived("a").viewer.unwrap_or_default();
    assert!(store.file_gone("a", &[viewer]));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
}

#[test]
fn a_file_found_resets_the_one_chance() {
    let mut store = MediaStore::default();
    store.open(picture("a", 10, 10), (100, 100));
    let (_, ticket) = store.arrived("a").viewer.unwrap_or_default();
    assert!(store.file_gone("a", &[ticket]));
    assert_eq!(store.to_ask().as_deref(), Some("a"));
    store.arrived("a");
    store.file_found("a");
    // Lost again later, after it was read once: one more request.
    assert!(store.file_gone("a", &[ticket]));
}

#[test]
fn a_file_gone_for_work_no_longer_wanted_asks_nothing() {
    let mut store = MediaStore::default();
    store.open(picture("a", 10, 10), (100, 100));
    let (_, ticket) = store.arrived("a").viewer.unwrap_or_default();
    store.close();
    assert!(!store.file_gone("a", &[ticket]));
    assert_eq!(store.to_ask(), None);
}

#[test]
fn only_pictures_in_the_sessions_own_stores_are_opened() {
    let dir = folder();
    let bytes = raw(ImageFormat::Png, 20, 20);
    let len = bytes.len() as u64;
    // The two places the engine keeps a session's pictures.
    let cached = write(&dir, "a.png", &bytes);
    let attached = dir
        .path()
        .join(file::ATTACHMENTS)
        .join(SESSION)
        .join("att1")
        .join("b.png");
    put(&attached, &bytes);
    for path in [&cached, &attached] {
        assert!(
            scale_at(&dir, path, len, 10, 10).is_ok(),
            "{}",
            path.display()
        );
    }
    // The same harmless picture elsewhere: beside the stores, in another
    // session's folder, at the top of a store.
    let beside = dir.path().join("elsewhere").join("c.png");
    let other = dir.path().join(file::FEED_IMAGES).join("s2").join("d.png");
    let top = dir.path().join(file::FEED_IMAGES).join("e.png");
    for path in [&beside, &other, &top] {
        put(path, &bytes);
        assert_eq!(
            scale_at(&dir, path, len, 10, 10).err(),
            Some(FileFailure::Picture(ImageFailure::Failed)),
            "a file outside the session's image stores was opened: {}",
            path.display()
        );
    }
    // Refused before any opening: a missing file there is not "gone",
    // which would be asked for again.
    let missing = dir.path().join("elsewhere").join("missing.png");
    assert_eq!(
        scale_at(&dir, &missing, len, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Failed)),
        "a path outside the stores was looked up on disk"
    );
    // Without a session, nothing.
    assert_eq!(
        scale_file(&cached, len, &stores(&dir), "", 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Failed))
    );
}

#[cfg(windows)]
#[test]
fn a_folder_link_inside_a_store_does_not_lead_out_of_it() {
    let dir = folder();
    let bytes = raw(ImageFormat::Png, 20, 20);
    let outside = dir.path().join("elsewhere");
    put(&outside.join("c.png"), &bytes);
    let link = stored(&dir, "link");
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    // A junction needs no rights; `mklink` is the plain way to make one.
    let made = navak_win::spawn::command("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(made.success(), "mklink /J");
    let through = link.join("c.png");
    assert!(std::fs::metadata(&through).is_ok(), "the link works");
    assert_eq!(
        scale_at(&dir, &through, bytes.len() as u64, 10, 10).err(),
        Some(FileFailure::Picture(ImageFailure::Failed)),
        "a file reached through a link out of the store was opened"
    );
}

#[test]
fn a_wide_panorama_is_scaled_on_the_way_in() {
    // Its height already fits the box: the old block factor kept the full
    // 20000-pixel width, 12 MB of raster for a 320×2 thumbnail.
    for (w, h) in [(20_000, 150), (150, 20_000)] {
        let png = raw(ImageFormat::Png, w, h);
        let decoded = scale_bytes(&png, 320, 240).unwrap_or_else(|e| panic!("{e:?}"));
        let (long, short) = if w > h {
            (decoded.width, decoded.height)
        } else {
            (decoded.height, decoded.width)
        };
        assert!(
            (239..=320).contains(&long) && (1..=3).contains(&short),
            "{w}×{h} came out {}×{}",
            decoded.width,
            decoded.height
        );
        assert!(
            decoded.peak_raster <= 1 << 20,
            "{w}×{h}: the decode held {} bytes of raster for a thumbnail",
            decoded.peak_raster
        );
    }
}

#[test]
fn a_png_whose_rows_alone_pass_the_working_set_is_refused_before_decoding() {
    // Nine million pixels in one row: within the pixel limit, but the
    // decoder's own row buffers would hold tens of megabytes.
    let wide = image::GrayImage::new(9_000_000, 1);
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(wide)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        scale_bytes(bytes.get_ref(), 320, 240).err(),
        Some(ImageFailure::TooLarge),
        "a PNG past the decode working set was decoded"
    );
}
