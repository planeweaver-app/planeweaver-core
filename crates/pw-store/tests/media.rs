//! The campaign media library: a metadata-only scan, lossless WebP import,
//! animated GIFs kept whole, video copied, and folders filed without losing a
//! file. These tests use temporary directories and small generated files;
//! nothing here reads the user's real campaigns.

use std::path::{Path, PathBuf};

use image::{Delay, Frame, Rgba, RgbaImage};
use pw_store::library::ThumbnailCache;
use pw_store::media::{MediaConversion, MediaImportStatus, MediaKind, MediaStore};

/// A directory that cleans itself up.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("planeweaver-media-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("a temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A campaign directory with an empty `media/` folder.
fn campaign(directory: &TempDir) -> PathBuf {
    let campaign = directory.path().join("Campaign");
    std::fs::create_dir_all(campaign.join("media")).unwrap();
    campaign
}

fn pattern(width: u32, height: u32) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        Rgba([
            (x * 17 % 256) as u8,
            (y * 29 % 256) as u8,
            ((x + y) * 7 % 256) as u8,
            255,
        ])
    })
}

fn write_jpeg(path: &Path, width: u32, height: u32) {
    let image = image::DynamicImage::ImageRgba8(pattern(width, height)).to_rgb8();
    image
        .save_with_format(path, image::ImageFormat::Jpeg)
        .unwrap();
}

fn write_animated_gif(path: &Path, frames: usize) {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(file);
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for index in 0..frames {
        let image = RgbaImage::from_pixel(6, 4, Rgba([(index * 40) as u8, 20, 200, 255]));
        let frame = Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(80, 1));
        encoder.encode_frame(frame).unwrap();
    }
}

fn gif_frames(path: &Path) -> usize {
    let file = std::fs::File::open(path).unwrap();
    let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file)).unwrap();
    image::AnimationDecoder::into_frames(decoder).count()
}

#[test]
fn the_scan_lists_media_and_folders_without_decoding() {
    let directory = TempDir::new("scan");
    let campaign = campaign(&directory);
    let media = campaign.join("media");

    pattern(5, 3).save(media.join("tavern.png")).unwrap();
    write_animated_gif(&media.join("loop.gif"), 3);
    std::fs::write(media.join("intro.mp4"), b"not really a video").unwrap();
    std::fs::create_dir_all(media.join("Chapter 1")).unwrap();
    write_jpeg(&media.join("Chapter 1/keep.jpg"), 4, 4);
    std::fs::create_dir_all(media.join(".planeweaver")).unwrap();
    pattern(4, 4)
        .save(media.join(".planeweaver/hidden.png"))
        .unwrap();
    std::fs::write(media.join("readme.txt"), b"not media").unwrap();
    // A corrupt picture is still a row: the scan is metadata only and does
    // not pretend to know whether the bytes decode.
    std::fs::write(media.join("broken.png"), b"not a PNG").unwrap();

    let index = MediaStore::new(&campaign).index();
    assert!(index.errors.is_empty());
    let names: Vec<&str> = index
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["keep", "broken", "intro", "loop", "tavern"],
        "every media file is listed, sorted by relative path (the folder sorts first)"
    );
    assert_eq!(index.folders, vec!["Chapter 1"]);
    assert_eq!(index.kind_count(MediaKind::Image), 3);
    assert_eq!(index.kind_count(MediaKind::Animation), 1);
    assert_eq!(index.kind_count(MediaKind::Video), 1);

    let keep = index
        .entry("Chapter 1/keep.jpg")
        .expect("the filed picture");
    assert_eq!(keep.folder.as_deref(), Some("Chapter 1"));
    assert_eq!(keep.kind, MediaKind::Image);
    assert!(keep.size > 0);
    assert!(keep.modified.is_some());

    assert_eq!(
        index.folders_in(None),
        vec!["Chapter 1".to_string()],
        "the immediate subfolders of the root"
    );
    assert_eq!(
        index.entries_in(Some("Chapter 1")).len(),
        1,
        "and the items directly in a folder"
    );
}

#[test]
fn a_still_picture_becomes_a_lossless_webp() {
    let directory = TempDir::new("webp");
    let campaign = campaign(&directory);
    let source = directory.path().join("art.png");
    let original = pattern(13, 9);
    original.save(&source).unwrap();

    let report = MediaStore::new(&campaign).import(std::slice::from_ref(&source));
    assert_eq!(report.stored_count(), 1);
    let outcome = report.stored().next().unwrap();
    let destination = outcome.destination().unwrap();
    assert_eq!(destination.extension().unwrap(), "webp");
    assert_eq!(
        outcome.conversion(),
        Some(&MediaConversion::LosslessWebp {
            source_format: "png".to_string(),
            source_bytes: std::fs::metadata(&source).unwrap().len(),
        })
    );
    let decoded = image::open(destination).unwrap().to_rgba8();
    assert_eq!(
        decoded, original,
        "lossless: every source pixel survives the conversion"
    );
}

#[test]
fn a_jpeg_is_converted_from_its_own_decoded_pixels() {
    let directory = TempDir::new("jpeg");
    let campaign = campaign(&directory);
    let source = directory.path().join("photo.jpg");
    write_jpeg(&source, 12, 10);
    let source_pixels = image::open(&source).unwrap().to_rgba8();

    let report = MediaStore::new(&campaign).import(&[source]);
    let destination = report.stored().next().unwrap().destination().unwrap();
    assert_eq!(destination.extension().unwrap(), "webp");
    let decoded = image::open(destination).unwrap().to_rgba8();
    assert_eq!(
        decoded, source_pixels,
        "the decoder's pixels are kept exactly; the JPEG's own loss is not repeated"
    );
}

#[test]
fn an_animated_gif_keeps_its_animation_and_a_still_gif_becomes_webp() {
    let directory = TempDir::new("gif");
    let campaign = campaign(&directory);
    let animated = directory.path().join("loop.gif");
    write_animated_gif(&animated, 3);
    let still = directory.path().join("still.gif");
    pattern(5, 5)
        .save_with_format(&still, image::ImageFormat::Gif)
        .unwrap();

    let report = MediaStore::new(&campaign).import(&[animated.clone(), still]);
    assert_eq!(report.stored_count(), 2);

    let animated_outcome = report
        .stored()
        .find(|outcome| outcome.source == animated)
        .unwrap();
    let animated_destination = animated_outcome.destination().unwrap();
    assert_eq!(animated_destination.extension().unwrap(), "gif");
    assert_eq!(
        animated_outcome.conversion(),
        Some(&MediaConversion::AnimatedGifKept)
    );
    assert_eq!(
        gif_frames(animated_destination),
        3,
        "the animation is still three frames"
    );

    let still_outcome = report
        .stored()
        .find(|outcome| outcome.source.file_name().unwrap() == "still.gif")
        .unwrap();
    assert_eq!(
        still_outcome.destination().unwrap().extension().unwrap(),
        "webp"
    );
    assert!(matches!(
        still_outcome.conversion(),
        Some(MediaConversion::LosslessWebp { .. })
    ));
}

#[test]
fn a_video_is_copied_byte_for_byte() {
    let directory = TempDir::new("video");
    let campaign = campaign(&directory);
    let source = directory.path().join("intro.mp4");
    let bytes = b"\x00\x00\x00\x18ftypmp42pretend video bytes";
    std::fs::write(&source, bytes).unwrap();

    let report = MediaStore::new(&campaign).import(&[source]);
    let outcome = report.stored().next().unwrap();
    let destination = outcome.destination().unwrap();
    assert_eq!(destination.file_name().unwrap(), "intro.mp4");
    assert_eq!(outcome.conversion(), Some(&MediaConversion::VideoCopied));
    assert_eq!(std::fs::read(destination).unwrap(), bytes);
}

#[test]
fn an_import_never_overwrites_and_chooses_a_free_name() {
    let directory = TempDir::new("free-name");
    let campaign = campaign(&directory);
    let source = directory.path().join("art.png");
    pattern(4, 4).save(&source).unwrap();
    let store = MediaStore::new(&campaign);

    let first = store.import(std::slice::from_ref(&source));
    let first_destination = first
        .stored()
        .next()
        .unwrap()
        .destination()
        .unwrap()
        .to_path_buf();
    let second = store.import(&[source]);
    let outcome = second.stored().next().unwrap();
    let MediaImportStatus::Stored {
        destination,
        renamed,
        ..
    } = &outcome.status
    else {
        panic!("the second import stored the file");
    };
    assert!(renamed, "the second art.png gets a free name");
    assert_eq!(destination.file_name().unwrap(), "art (2).webp");
    assert_ne!(*destination, first_destination);
    assert!(first_destination.is_file(), "the first file is untouched");
}

#[test]
fn a_failed_conversion_copies_the_original_and_reports_it() {
    let directory = TempDir::new("failed");
    let campaign = campaign(&directory);
    let source = directory.path().join("broken.png");
    let bytes = b"this is not a PNG at all";
    std::fs::write(&source, bytes).unwrap();

    let report = MediaStore::new(&campaign).import(&[source]);
    assert_eq!(report.stored_count(), 1, "the file is still in the library");
    assert_eq!(report.conversion_failures().count(), 1);
    let outcome = report.stored().next().unwrap();
    let destination = outcome.destination().unwrap();
    assert_eq!(
        destination.extension().unwrap(),
        "png",
        "the original extension is kept so the file still opens"
    );
    assert_eq!(std::fs::read(destination).unwrap(), bytes);
    match outcome.conversion().unwrap() {
        MediaConversion::Failed { reason, copied_as } => {
            assert!(!reason.is_empty(), "the report carries the reason");
            assert_eq!(copied_as, "png");
        }
        other => panic!("expected a failed conversion, got {other:?}"),
    }
}

#[test]
fn a_non_media_file_is_skipped_with_its_reason() {
    let directory = TempDir::new("skip");
    let campaign = campaign(&directory);
    let source = directory.path().join("notes.txt");
    std::fs::write(&source, b"hello").unwrap();
    let report = MediaStore::new(&campaign).import(&[source]);
    assert_eq!(report.stored_count(), 0);
    let outcome = report.skipped().next().expect("one skip");
    assert!(outcome.reason().unwrap().contains("extension: txt"));
}

#[test]
fn a_webp_source_is_copied_unchanged() {
    let directory = TempDir::new("webp-source");
    let campaign = campaign(&directory);
    let source = directory.path().join("ready.webp");
    pattern(6, 6)
        .save_with_format(&source, image::ImageFormat::WebP)
        .unwrap();
    let bytes = std::fs::read(&source).unwrap();

    let report = MediaStore::new(&campaign).import(&[source]);
    let outcome = report.stored().next().unwrap();
    assert_eq!(outcome.conversion(), Some(&MediaConversion::AlreadyWebp));
    assert_eq!(
        std::fs::read(outcome.destination().unwrap()).unwrap(),
        bytes
    );
}

#[test]
fn folders_are_created_moved_into_and_deleted_without_losing_files() {
    let directory = TempDir::new("folders");
    let campaign = campaign(&directory);
    let store = MediaStore::new(&campaign);
    let source = directory.path().join("art.png");
    pattern(4, 4).save(&source).unwrap();
    store.import(&[source]);
    let index = store.index();
    let relative = index.entries[0].relative_path();

    assert_eq!(store.create_folder(None, "Chapter 1").unwrap(), "Chapter 1");
    store.create_folder(Some("Chapter 1"), "Battle").unwrap();
    assert_eq!(store.index().folders, vec!["Chapter 1", "Chapter 1/Battle"]);

    let moved = store
        .move_to_folder(&relative, Some("Chapter 1/Battle"))
        .unwrap();
    assert!(moved.is_file());
    assert!(
        store
            .index()
            .entry(&format!("Chapter 1/Battle/{relative}"))
            .is_some(),
        "the item's key gains the folder prefix"
    );

    assert!(
        store.create_folder(None, "Chapter 1").is_err(),
        "a folder that exists is refused, not reused"
    );
    assert!(
        store.create_folder(None, ".hidden").is_err(),
        "a dot folder is not offered, because the scan skips it"
    );
    assert!(
        store.create_folder(None, "a/b").is_err(),
        "one component only"
    );

    let report = store.delete_folder("Chapter 1/Battle").unwrap();
    assert_eq!(report.moved, 1);
    assert_eq!(
        store.index().folders,
        vec!["Chapter 1"],
        "the folder is gone and its parent stays"
    );
    assert!(
        store
            .index()
            .entries
            .iter()
            .any(|entry| entry.folder.as_deref() == Some("Chapter 1")),
        "the file moved up rather than being deleted"
    );
}

#[test]
fn a_move_refuses_to_overwrite_or_leave_the_library() {
    let directory = TempDir::new("move");
    let campaign = campaign(&directory);
    let store = MediaStore::new(&campaign);
    let first = directory.path().join("one.png");
    let second = directory.path().join("two.png");
    pattern(3, 3).save(&first).unwrap();
    pattern(3, 3).save(&second).unwrap();
    store.import(&[first, second]);
    store.create_folder(None, "A").unwrap();
    store.create_folder(None, "B").unwrap();

    store.move_to_folder("one.webp", Some("A")).unwrap();
    // Both folders hold a file called `one.webp` only if we put one there;
    // copy the second under the same name in B first.
    store.move_to_folder("two.webp", Some("B")).unwrap();
    let duplicate = campaign.join("media/B/one.webp");
    assert!(!duplicate.exists());
    std::fs::copy(campaign.join("media/A/one.webp"), &duplicate).unwrap();
    let result = store.move_to_folder("A/one.webp", Some("B"));
    assert!(result.is_err(), "B already holds one.webp");
    assert!(campaign.join("media/A/one.webp").is_file());

    assert!(
        store.move_to_folder("../outside.png", None).is_err(),
        "a path cannot leave the media folder"
    );
}

#[test]
fn a_media_thumbnail_uses_the_campaign_library_cache() {
    let directory = TempDir::new("thumbnail");
    let campaign = campaign(&directory);
    let source = directory.path().join("art.png");
    pattern(640, 480).save(&source).unwrap();
    let store = MediaStore::new(&campaign);
    store.import(&[source]);

    let index = store.index();
    let entry = index.entries.first().expect("the imported picture");
    let cache = ThumbnailCache::with_max_edge(directory.path().join("cache"), 160);
    let thumbnail = store.thumbnail(entry, &cache).expect("a thumbnail");
    assert!(thumbnail.width <= 160 && thumbnail.height <= 160);
    assert!(thumbnail.path.is_file());
    assert!(store.thumbnail(entry, &cache).unwrap().cached);
}
