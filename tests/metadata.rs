//! Titles, covers and chapters, in files built by hand.

mod common;

use std::io::Cursor;
use std::time::Duration;

use common::{add_chapter_track, change_movie, clip, clip_with_tags, copy, make, open, tag, words};
use mp4_tracer::{
    Chapter, Error, Format, Metadata, Picture, PictureFormat, TagKind, TagValue, TrackKind,
    TrackSettings, Writer,
};

/// Reads the metadata of a clip with one more box in `moov`.
fn read(more: &[u8]) -> Metadata {
    let data = change_movie(&clip("clip.mp4"), |moov| [more, moov].concat());
    open(&data).unwrap().metadata().clone()
}

/// What `read` finds in it, without what the clip has itself.
fn tags(more: &[u8]) -> Vec<(TagKind, String, TagValue)> {
    let own = read(&[]).tags().len();
    let metadata = read(more);
    let tags = metadata.tags();
    let tags = tags[..tags.len() - own].iter();
    tags.map(|tag| (tag.kind, tag.name.clone(), tag.value.clone()))
        .collect()
}

fn text(text: &str) -> TagValue {
    TagValue::Text(text.to_string())
}

fn meta(version: &[u8], handler: &[u8; 4], boxes: &[&[u8]]) -> Vec<u8> {
    let hdlr = make(b"hdlr", &[&[0; 8], handler, &[0; 13]]);
    make(b"meta", &[version, &hdlr, &boxes.concat()])
}

#[test]
fn tags_of_mp4() {
    let own = |parts: &[&[u8]]| make(b"----", parts);
    let mean = make(b"mean", &[&[0; 4], b"com.apple.iTunes"]);
    let label = make(b"name", &[&[0; 4], b"LABEL"]);
    let data = make(b"data", &[&words(&[1, 0]), b"Moonforge"]);
    let two = [
        make(b"data", &[&words(&[1, 0]), b"Whiplash"]),
        make(b"data", &[&words(&[1, 0]), b"Calypso"]),
    ];
    let ilst = [
        make(b"\xa9ART", &[&two.concat()]),
        tag(b"gnre", 0, &[0, 9]),
        tag(b"disk", 0, &[0, 0, 0, 1, 0, 2]),
        tag(b"tmpo", 21, &[0, 120]),
        tag(b"tves", 21, &[0xff, 0xfe]),
        tag(b"tvsn", 22, &[0xff, 0xfe]),
        // The type is wrong.
        tag(b"covr", 13, b"\x89PNG"),
        tag(b"covr", 14, b""),
        own(&[&mean, &label, &data]),
        // Without a name.
        own(&[&mean, &data]),
        tag(b"abcd", 0, &[1, 2]),
        // Damaged.
        tag(b"trkn", 0, &[0]),
        make(b"\xa9nam", &[&make(b"data", &[&[0; 6]])]),
    ];
    let meta = meta(&[0; 4], b"mdir", &[&make(b"ilst", &[&ilst.concat()])]);
    let udta = make(b"udta", &[&meta]);
    let found = tags(&udta);
    let expected = [
        (TagKind::Artist, "©ART", text("Whiplash")),
        (TagKind::Artist, "©ART", text("Calypso")),
        (TagKind::Genre, "gnre", text("Jazz")),
        (TagKind::Disc, "disk", TagValue::NumberOf(1, 2)),
        (TagKind::Other, "tmpo", TagValue::Integer(120)),
        (TagKind::Episode, "tves", TagValue::Integer(-2)),
        (TagKind::Season, "tvsn", TagValue::Integer(0xfffe)),
    ];
    for (found, expected) in found.iter().zip(expected) {
        assert_eq!((found.0, &found.1[..], found.2.clone()), expected);
    }
    let TagValue::Picture(cover) = &found[7].2 else {
        panic!("{:?}", found[7]);
    };
    assert_eq!(cover.format, PictureFormat::Png);
    assert_eq!(cover.data, b"\x89PNG");
    let label = "----:com.apple.iTunes:LABEL".to_string();
    assert_eq!(found[8], (TagKind::Other, label, text("Moonforge")));
    let data = TagValue::Data(0, vec![1, 2]);
    assert_eq!(found[9], (TagKind::Other, "abcd".to_string(), data));
    assert_eq!(found.len(), 10);

    let metadata = read(&udta);
    assert_eq!(metadata.text(TagKind::Artist), Some("Whiplash"));
    assert_eq!(metadata.number(TagKind::Disc), Some(1));
    assert_eq!(metadata.cover(), Some(cover));
    assert_eq!(metadata.text(TagKind::Title), None);
}

#[test]
fn tags_of_new_mov() {
    let long = [b'x'; 300];
    let names = [
        make(b"mdta", &[b"com.apple.quicktime.title"]),
        make(b"mdta", &[b"com.apple.quicktime.location.ISO6709"]),
        make(b"mdta", &[&long]),
        make(b"mdta", &[b"com.example.rating"]),
    ];
    let keys = make(b"keys", &[&words(&[0, 4]), &names.concat()]);
    let ilst = [
        tag(&[0, 0, 0, 2], 1, b"+27.5+086.5/"),
        tag(&[0, 0, 0, 1], 2, b"\0M\x26\x3a"),
        tag(&[0, 0, 0, 3], 1, b"left out"),
        tag(&[0, 0, 0, 4], 23, &4.5f32.to_be_bytes()),
    ];
    let ilst = make(b"ilst", &[&ilst.concat()]);
    // Directly in `moov`, and without a version.
    let found = tags(&meta(&[], b"mdta", &[&keys, &ilst]));
    let expected = [
        (
            TagKind::Location,
            "com.apple.quicktime.location.ISO6709",
            text("+27.5+086.5/"),
        ),
        (TagKind::Title, "com.apple.quicktime.title", text("M☺")),
        (TagKind::Other, "com.example.rating", TagValue::Float(4.5)),
    ];
    let expected = expected.map(|(kind, name, value)| (kind, name.to_string(), value));
    assert_eq!(found, expected);
}

#[test]
fn tags_of_old_mov() {
    // English in the encoding of the Macintosh, then German.
    let name = make(b"\xa9nam", &[b"\0\x05\0\0M\x9anch\0\x04\0\x02Mond"]);
    let artist = make(b"\xa9ART", &["\0\x06\u{15}\u{7f}Mönch".as_bytes()]);
    let damaged = make(b"\xa9alb", &[b"\0\x09\0\0Cal"]);
    let end = [0; 4];
    let found = tags(&make(b"udta", &[&name, &artist, &damaged, &end]));
    let expected = [
        (TagKind::Title, "©nam", text("Mönch")),
        (TagKind::Title, "©nam", text("Mond")),
        (TagKind::Artist, "©ART", text("Mönch")),
    ];
    let expected = expected.map(|(kind, name, value)| (kind, name.to_string(), value));
    assert_eq!(found, expected);
}

/// Start, end and title.
fn chapters(data: &[u8]) -> Vec<(u64, u64, String)> {
    let chapters = open(data).unwrap().chapters().unwrap();
    let millis = |time: Duration| time.as_millis() as u64;
    let chapters = chapters.into_iter();
    chapters
        .map(|chapter| (millis(chapter.start), millis(chapter.end), chapter.title))
        .collect()
}

#[test]
fn chapters_of_a_track() {
    let data = clip_with_tags();
    let expected = [(0, 300, "First"), (300, 600, ""), (600, 900, "Mönch")];
    let expected = expected.map(|(start, end, title)| (start, end, title.to_string()));
    assert_eq!(chapters(&data), expected);

    let mut reader = open(&data).unwrap();
    let kinds = reader.tracks().iter();
    let kinds: Vec<_> = kinds
        .map(|track| (track.kind(), track.is_chapters()))
        .collect();
    let expected = [
        (TrackKind::Video, false),
        (TrackKind::Audio, false),
        (TrackKind::Text, true),
    ];
    assert_eq!(kinds, expected);
    // Reading them changes nothing else.
    let first = reader.next_packet().unwrap().unwrap();
    reader.select(&[0, 1, 2]);
    reader.chapters().unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, first.data);
    assert_eq!(reader.metadata().text(TagKind::Title), Some("Moonforge"));
    assert_eq!(reader.metadata().number(TagKind::Track), Some(3));
}

#[test]
fn chapters_of_nero() {
    // Only `chpl`: the track is gone.
    let data = clip_with_tags();
    let at = data.windows(4).position(|kind| kind == b"text").unwrap();
    let mut data = data;
    data[at] = b'x';
    let expected = [(0, 400, "One"), (400, 1000, "Two")];
    let expected = expected.map(|(start, end, title)| (start, end, title.to_string()));
    assert_eq!(chapters(&data), expected);
    // None at all.
    assert_eq!(chapters(&clip("clip.mp4")), []);
    // An empty track.
    assert_eq!(
        chapters(&add_chapter_track(&clip("clip.mp4"), &[], &[])),
        []
    );
}

#[test]
fn names_of_tracks() {
    let data = change_movie(&clip("clip.mp4"), |moov| {
        common::map_boxes(moov, |kind, contents| match kind {
            b"trak" => {
                let name = make(b"name", &[b"Commentary"]);
                make(kind, &[contents, &make(b"udta", &[&name])])
            }
            _ => make(kind, &[contents]),
        })
    });
    let reader = open(&data).unwrap();
    assert_eq!(reader.tracks()[0].name(), Some("Commentary"));
    let data = clip("clip.mp4");
    assert_eq!(open(&data).unwrap().tracks()[0].name(), None);
}

/// Copies a clip after `prepare` has set something.
fn rewrite(
    data: &[u8],
    tracks: &[usize],
    format: Format,
    prepare: impl Fn(&mut Writer<Cursor<Vec<u8>>>),
) -> Vec<u8> {
    let mut writer = Writer::new(Cursor::new(Vec::new()), format).unwrap();
    prepare(&mut writer);
    writer.copy(&mut open(data).unwrap(), tracks).unwrap();
    writer.finish().unwrap().into_inner()
}

/// Kinds and values of all tags.
fn values(data: &[u8]) -> Vec<(TagKind, TagValue)> {
    let reader = open(data).unwrap();
    let tags = reader.metadata().tags().iter();
    tags.map(|tag| (tag.kind, tag.value.clone())).collect()
}

#[test]
fn new_files_have_metadata() {
    let mut metadata = Metadata::new();
    metadata.add(TagKind::Artist, "Whiplash");
    metadata.add(TagKind::Title, "Moonforge ☾");
    metadata.add(TagKind::Artist, "Calypso");
    metadata.add(TagKind::Artist, "Calypso");
    metadata.add(TagKind::Track, TagValue::NumberOf(3, 12));
    metadata.add(TagKind::Season, 2);
    metadata.add(TagKind::Date, "2020-02-03");
    metadata.add(TagKind::Location, "+27.5+086.5/");
    metadata.add(TagKind::Lyrics, "la".repeat(40_000));
    metadata.add(TagKind::Cover, Picture::new(b"\x89PNG".to_vec()));
    metadata.add(TagKind::Comment, "gone");
    metadata.remove(TagKind::Comment);
    metadata.add_other("tmpo", 120);
    metadata.add_other("----:com.example:RATING", TagValue::Float(4.5));
    metadata.add_other("com.example.big", i64::MIN);
    metadata.add_other("com.example.data", TagValue::Data(0, vec![1]));
    for format in [Format::Mp4, Format::Mov] {
        let set = |writer: &mut Writer<_>| writer.set_metadata(metadata.clone());
        // The clip has metadata too, which this replaces.
        let data = rewrite(&clip_with_tags(), &[0], format, set);
        let track = match format {
            Format::Mp4 => TagValue::NumberOf(3, 12),
            Format::Mov => text("3/12"),
        };
        let expected = [
            (TagKind::Artist, text("Whiplash")),
            (TagKind::Artist, text("Calypso")),
            (TagKind::Title, text("Moonforge ☾")),
            (TagKind::Track, track),
            (TagKind::Season, TagValue::Integer(2)),
            (TagKind::Date, text("2020-02-03")),
            (TagKind::Location, text("+27.5+086.5/")),
            (TagKind::Lyrics, text(&"la".repeat(40_000))),
            (TagKind::Cover, Picture::new(b"\x89PNG".to_vec()).into()),
            (TagKind::Other, TagValue::Integer(120)),
            (TagKind::Other, TagValue::Float(4.5)),
            (TagKind::Other, TagValue::Integer(i64::MIN)),
            (TagKind::Other, TagValue::Data(0, vec![1])),
        ];
        assert_eq!(values(&data), expected, "{format:?}");
        // Back and forth.
        for next in [Format::Mov, Format::Mp4] {
            let again = copy(&copy(&data, next).unwrap(), format).unwrap();
            let again = values(&again);
            let is_kept = |tag| again.contains(tag);
            assert!(expected.iter().all(is_kept), "{again:?}");
        }
    }
}

#[test]
fn copies_have_metadata_and_chapters() {
    let data = clip_with_tags();
    // With and without the track that has the chapters.
    for tracks in [&[0, 1, 2][..], &[0, 1], &[1]] {
        for format in [Format::Mp4, Format::Mov] {
            let copied = rewrite(&data, tracks, format, |_| {});
            assert_eq!(chapters(&copied), chapters(&data), "{tracks:?}");
            let reader = open(&copied).unwrap();
            let metadata = reader.metadata();
            assert_eq!(metadata.text(TagKind::Title), Some("Moonforge"));
            assert_eq!(metadata.number(TagKind::Track), Some(3));
            assert_eq!(metadata.cover().unwrap().data, b"\xff\xd8\xff\xe0");
            let (last, others) = reader.tracks().split_last().unwrap();
            assert_eq!(others.len(), tracks.len().min(2));
            assert!(last.is_chapters() && !last.is_enabled());
            assert!(!others.iter().any(|track| track.is_chapters()));
            assert_eq!(reader.duration(), Duration::from_secs(1));
        }
    }
    // The first file decides.
    let mut writer = Writer::new(Cursor::new(Vec::new()), Format::Mp4).unwrap();
    writer.copy(&mut open(&data).unwrap(), &[0]).unwrap();
    let other = add_chapter_track(&clip("clip.mp4"), &[], &[b"Other"]);
    let new = writer.copy(&mut open(&other).unwrap(), &[1, 2, 0]).unwrap();
    assert_eq!(new, [Some(1), None, Some(2)]);
    let both = writer.finish().unwrap().into_inner();
    assert_eq!(chapters(&both), chapters(&data));
}

#[test]
fn new_files_have_chapters() {
    let millis = Duration::from_millis;
    let list = vec![
        Chapter::new(millis(500), millis(800), "Zwei ☾"),
        Chapter::new(millis(200), millis(500), "ö".repeat(200)),
        Chapter::new(millis(2000), millis(3000), "after the end"),
    ];
    for format in [Format::Mp4, Format::Mov] {
        let set = |writer: &mut Writer<_>| writer.set_chapters(list.clone()).unwrap();
        let data = rewrite(&clip("clip.mp4"), &[0, 1], format, set);
        let expected = [
            (200, 500, "ö".repeat(200)),
            (500, 800, "Zwei ☾".to_string()),
        ];
        assert_eq!(chapters(&data), expected);
        // The other way, which has less room and no ends.
        let mut data = data;
        let at = data.windows(4).position(|kind| kind == b"chap");
        data[at.unwrap()] = b'x';
        let expected = [
            (200, 500, "ö".repeat(127)),
            (500, 1000, "Zwei ☾".to_string()),
        ];
        match format {
            // Both tracks refer to it.
            Format::Mp4 => {
                let at = data.windows(4).position(|kind| kind == b"chap");
                data[at.unwrap()] = b'x';
                assert_eq!(chapters(&data), expected);
            }
            Format::Mov => assert_eq!(chapters(&data).len(), 2),
        }
    }
    let mut writer = Writer::new(Cursor::new(Vec::new()), Format::Mp4).unwrap();
    let late = vec![Chapter::new(Duration::MAX, Duration::MAX, "late")];
    let result = writer.set_chapters(late);
    assert!(matches!(result, Err(Error::InvalidInput(_))));
}

#[test]
fn new_tracks_have_names() {
    let data = clip("clip.mp4");
    let reader = open(&data).unwrap();
    let settings = TrackSettings::like(&reader.tracks()[1]).with_name("Commentary");
    let mut writer = Writer::new(Cursor::new(Vec::new()), Format::Mp4).unwrap();
    writer.add_track(settings).unwrap();
    let data = writer.finish().unwrap().into_inner();
    for format in [Format::Mp4, Format::Mov] {
        let copied = copy(&data, format).unwrap();
        let copied = open(&copied).unwrap();
        assert_eq!(copied.tracks()[0].name(), Some("Commentary"));
    }
}
