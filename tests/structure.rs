//! Files built by hand, with what FFmpeg does not write.

mod common;

use common::{copy, make, open, read_all, words};
use mp4_tracer::{Codec, Error, Format, FourCc, Sample, Track, TrackKind};

const IDENTITY: [i64; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

/// What goes into a track.
struct Parts {
    handler: &'static [u8; 4],
    timescale: i64,
    language: i64,
    matrix: [i64; 9],
    /// Boxes in `trak`.
    edits: Vec<u8>,
    dinf: Vec<u8>,
    /// Boxes in `stsd`.
    descriptions: Vec<u8>,
    stsd_version: i64,
    /// The other boxes in `stbl`.
    table: Vec<u8>,
}

impl Default for Parts {
    fn default() -> Parts {
        Parts {
            handler: b"vide",
            timescale: 100,
            language: 0,
            matrix: IDENTITY,
            edits: Vec::new(),
            dinf: Vec::new(),
            descriptions: picture_description(b"avc1", &make(b"avcC", &[&[1, 2, 3]])),
            stsd_version: 0,
            table: Vec::new(),
        }
    }
}

impl Parts {
    fn build(&self, id: i64) -> Vec<u8> {
        let tkhd = [&[1, 0, 0, id, 0, 0, 0, 0, 0, 0][..], &self.matrix, &[0, 0]].concat();
        let tkhd = make(b"tkhd", &[&words(&tkhd)]);
        let mdhd = [0, 0, 0, self.timescale, 0, self.language << 16];
        let mdhd = make(b"mdhd", &[&words(&mdhd)]);
        let hdlr = make(
            b"hdlr",
            &[&words(&[0, 0]), self.handler, &words(&[0, 0, 0])],
        );
        let stsd = [self.stsd_version << 24, 1];
        let stsd = make(b"stsd", &[&words(&stsd), &self.descriptions]);
        let stbl = make(b"stbl", &[&stsd, &self.table]);
        let minf = make(b"minf", &[&self.dinf, &stbl]);
        let mdia = make(b"mdia", &[&mdhd, &hdlr, &minf]);
        make(b"trak", &[&tkhd, &self.edits, &mdia])
    }
}

/// A file with some boxes in `moov`, and data after it.
fn file(moov: &[&[u8]], rest: &[u8]) -> Vec<u8> {
    let mvhd = make(b"mvhd", &[&words(&[0, 0, 0, 1000, 0])]);
    let ftyp = make(b"ftyp", &[b"isom", &[0; 4]]);
    let moov = make(b"moov", &[&mvhd, &moov.concat()]);
    [&ftyp, &moov, rest].concat()
}

fn track(parts: &Parts) -> Track {
    let mut data = file(&[&parts.build(1)], &[]);
    // As much as the samples may take up.
    data.extend(make(b"mdat", &[&[0; 4000]]));
    open(&data).unwrap().tracks()[0].clone()
}

fn picture_description(format: &[u8; 4], boxes: &[u8]) -> Vec<u8> {
    let mut fields = [0; 78];
    fields[7] = 1;
    fields[24..28].copy_from_slice(&[0, 64, 0, 48]);
    make(format, &[&fields, boxes])
}

fn sound_description(
    format: &[u8; 4],
    version: u8,
    channels: u8,
    bits: u8,
    rate: u16,
    rest: &[u8],
) -> Vec<u8> {
    let mut fields = [0; 28];
    fields[7] = 1;
    fields[9] = version;
    fields[17] = channels;
    fields[19] = bits;
    fields[24..26].copy_from_slice(&rate.to_be_bytes());
    make(format, &[&fields, rest])
}

/// The first box after version and flags has the number of entries.
fn table(kind: &[u8; 4], entry_size: usize, values: &[i64]) -> Vec<u8> {
    let count = (values.len() / entry_size) as i64;
    make(kind, &[&words(&[0, count]), &words(values)])
}

fn stsz(size: i64, count: i64, sizes: &[i64]) -> Vec<u8> {
    make(b"stsz", &[&words(&[0, size, count]), &words(sizes)])
}

/// Places, times and more, to compare.
fn list(track: &Track) -> Vec<(u64, u32, i64, i64, u32, bool)> {
    let fields = |s: Sample| {
        (
            s.offset,
            s.size,
            s.time,
            s.decode_time,
            s.duration,
            s.is_key,
        )
    };
    track.samples().map(fields).collect()
}

#[test]
fn compact_sizes_and_long_offsets() {
    let descriptions = [
        Parts::default().descriptions,
        picture_description(b"hvc1", &make(b"hvcC", &[&[4, 5]])),
    ];
    let stz2 = make(b"stz2", &[&words(&[0, 4, 5]), &[0x12, 0x34, 0x50]]);
    let co64 = [&words(&[0, 3])[..], &words(&[0, 100, 0, 200, 1, 0])].concat();
    let parts = Parts {
        descriptions: descriptions.concat(),
        table: [
            stz2,
            make(b"co64", &[&co64]),
            // Two samples in each of the first two chunks, then one.
            table(b"stsc", 3, &[1, 2, 1, 3, 1, 2]),
            // The last duration is missing.
            table(b"stts", 2, &[2, 10, 1, 20]),
            table(b"ctts", 2, &[1, 5, 2, -5, 2, 0]),
            table(b"stss", 1, &[1, 4]),
        ]
        .concat(),
        ..Parts::default()
    };
    let track = track(&parts);
    let expected = [
        (100, 1, 5, 0, 10, true),
        (101, 2, 5, 10, 10, false),
        (200, 3, 15, 20, 20, false),
        (203, 4, 40, 40, 20, true),
        (1 << 32, 5, 60, 60, 20, false),
    ];
    assert_eq!(list(&track), expected);
    assert_eq!(track.sample(4).unwrap().description, 1);
    assert_eq!(track.descriptions()[0].codec(), Codec::H264);
    assert_eq!(track.descriptions()[0].config(), Some(&[1, 2, 3][..]));
    assert_eq!(track.descriptions()[1].codec(), Codec::Hevc);
    assert_eq!(track.descriptions()[1].config(), Some(&[4, 5][..]));
    assert_eq!(track.duration(), 80);
}

/// Three samples with a duration of 100.
fn simple_table() -> Vec<u8> {
    [
        stsz(4, 3, &[]),
        table(b"stco", 1, &[50]),
        table(b"stsc", 3, &[1, 3, 1]),
        table(b"stts", 2, &[3, 100]),
    ]
    .concat()
}

#[test]
fn key_samples() {
    let keys = |stss: &[u8]| {
        let parts = Parts {
            table: [&simple_table(), stss].concat(),
            ..Parts::default()
        };
        let track = track(&parts);
        let keys: Vec<_> = track.samples().map(|sample| sample.is_key).collect();
        (keys, track.key_sample_at(150), track.key_sample_at(-1))
    };
    // Without the box all samples are key samples.
    assert_eq!(keys(&[]), (vec![true; 3], 1, 0));
    assert_eq!(keys(&table(b"stss", 1, &[])), (vec![false; 3], 0, 0));
    let last = table(b"stss", 1, &[3]);
    assert_eq!(keys(&last), (vec![false, false, true], 2, 2));
}

#[test]
fn edits_move_a_track() {
    let with_edits = |edits: &[i64]| {
        track(&Parts {
            edits: make(b"edts", &[&table(b"elst", 3, edits)]),
            table: simple_table(),
            ..Parts::default()
        })
    };
    // Nothing for half a second, then two seconds from 0.3 on. The movie has
    // 1000 units per second, the track 100.
    let edited = with_edits(&[500, -1, 0x10000, 2000, 30, 0x10000]);
    let times: Vec<_> = edited.samples().map(|sample| sample.time).collect();
    assert_eq!(times, [20, 120, 220]);
    assert_eq!(edited.duration(), 250);
    assert_eq!(edited.edits().len(), 2);
    assert_eq!(edited.edits()[0].start, None);
    assert_eq!(edited.edits()[1].start, Some(30));
    // Without a duration it goes on to the end.
    assert_eq!(with_edits(&[0, 30, 0x10000]).duration(), 270);
}

/// Goes through a file with one track of ten samples, each with a duration of
/// 10, and with a key sample every four. `edits` are in the same units.
/// Returns the first bytes, the times, and when they are shown.
fn play(edits: &[i64], start: Option<u64>) -> Vec<(u8, i64, Option<std::ops::Range<i64>>)> {
    let edits: Vec<_> = edits.chunks(2).map(|e| [e[0], e[1], 0x10000]).collect();
    let build = |offset| {
        let parts = Parts {
            timescale: 1000,
            edits: make(b"edts", &[&table(b"elst", 3, &edits.concat())]),
            table: [
                stsz(1, 10, &[]),
                table(b"stco", 1, &[offset]),
                table(b"stsc", 3, &[1, 10, 1]),
                table(b"stts", 2, &[10, 10]),
                table(b"stss", 1, &[1, 5, 9]),
            ]
            .concat(),
            ..Parts::default()
        };
        let data = make(b"mdat", &[&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]]);
        file(&[&parts.build(1)], &data)
    };
    let length = build(0).len() as i64;
    let data = build(length - 10);
    let mut reader = open(&data).unwrap();
    if let Some(start) = start {
        reader.seek(std::time::Duration::from_millis(start));
    }
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push((packet.data[0], packet.sample.time, packet.shown));
    }
    packets
}

#[test]
fn packets_follow_all_edits() {
    let shown = |number, time: i64| (number, time, Some(time..time + 10));
    // Leaves out samples 2 to 5. Sample 6 needs the ones from the key on.
    let cut = [20, 0, 40, 60];
    let second_part = [
        (4, 0, None),
        (5, 10, None),
        shown(6, 20),
        shown(7, 30),
        shown(8, 40),
        shown(9, 50),
    ];
    let expected = [&[shown(0, 0), shown(1, 10)][..], &second_part].concat();
    assert_eq!(play(&cut, None), expected);
    assert_eq!(play(&cut, Some(10)), play(&cut, None));
    assert_eq!(play(&cut, Some(20)), second_part);
    assert_eq!(play(&cut, Some(39)), second_part);
    assert_eq!(play(&cut, Some(45)), second_part[4..]);
    assert_eq!(play(&cut, Some(1000)), second_part[4..]);

    // A pause.
    let pause = [10, 0, 30, -1, 10, 40];
    let expected = [shown(0, 0), shown(4, 40)];
    assert_eq!(play(&pause, None), expected);
    assert_eq!(play(&pause, Some(25)), expected[1..]);

    // The same twice, and an end within a sample.
    let expected = [
        shown(0, 0),
        (1, 10, Some(10..15)),
        shown(0, 15),
        (1, 25, Some(25..30)),
    ];
    assert_eq!(play(&[15, 0, 15, 0], None), expected);

    // Another order.
    assert_eq!(play(&[10, 80, 10, 40], None), [shown(8, 0), shown(4, 10)]);

    // A part that is not in the file, and a start within a sample.
    let expected = [(4, 5, None), (5, 15, Some(20..25)), shown(6, 25)];
    assert_eq!(play(&[20, 500, 15, 55], None), expected);
}

#[test]
fn uncompressed_audio_with_old_tables() {
    // Old files say that samples have one byte, although these have four.
    let parts = Parts {
        handler: b"soun",
        timescale: 8000,
        descriptions: sound_description(b"twos", 0, 2, 16, 8000, &[]),
        table: [
            stsz(1, 1500, &[]),
            table(b"stco", 1, &[1000, 7000]),
            table(b"stsc", 3, &[1, 1200, 1, 2, 300, 1]),
            table(b"stts", 2, &[1500, 1]),
        ]
        .concat(),
        ..Parts::default()
    };
    let track = track(&parts);
    let expected = [
        (1000, 4096, 0, 0, 1024, true),
        (5096, 704, 1024, 1024, 176, true),
        (7000, 1200, 1200, 1200, 300, true),
    ];
    assert_eq!(list(&track), expected);
    let audio = track.descriptions()[0].audio().unwrap();
    assert_eq!((audio.channels, audio.sample_rate), (2, 8000));
    assert!(audio.pcm.unwrap().is_big_endian);
}

#[test]
fn compressed_audio_with_old_tables() {
    // 64 samples make 34 bytes for each of the two channels.
    let fields = words(&[64, 34, 68, 2]);
    let parts = Parts {
        handler: b"soun",
        timescale: 8000,
        descriptions: sound_description(b"ima4", 1, 2, 16, 8000, &fields),
        table: [
            stsz(1, 64 * 20, &[]),
            table(b"stco", 1, &[1000]),
            table(b"stsc", 3, &[1, 64 * 20, 1]),
            table(b"stts", 2, &[64 * 20, 1]),
        ]
        .concat(),
        ..Parts::default()
    };
    let expected = [
        (1000, 68 * 16, 0, 0, 1024, true),
        (1000 + 68 * 16, 68 * 4, 1024, 1024, 256, true),
    ];
    assert_eq!(list(&track(&parts)), expected);
}

#[test]
fn version_1_of_audio_differs_between_mp4_and_mov() {
    let srat = make(b"srat", &[&words(&[0, 96_000])]);
    let config = make(b"dOps", &[&[7; 11]]);
    let mp4 = Parts {
        handler: b"soun",
        stsd_version: 1,
        descriptions: sound_description(b"Opus", 1, 2, 16, 1, &[srat, config.clone()].concat()),
        ..Parts::default()
    };
    let parsed = track(&mp4);
    let description = &parsed.descriptions()[0];
    assert_eq!(description.audio().unwrap().sample_rate, 96_000);
    assert_eq!(description.config(), Some(&[7; 11][..]));

    let wave = make(b"wave", &[&config]);
    let mov = Parts {
        handler: b"soun",
        descriptions: sound_description(b"Opus", 1, 2, 16, 48_000, &[&[0; 16], &wave[..]].concat()),
        ..Parts::default()
    };
    let parsed = track(&mov);
    let description = &parsed.descriptions()[0];
    assert_eq!(description.audio().unwrap().sample_rate, 48_000);
    assert_eq!(description.config(), Some(&[7; 11][..]));
}

#[test]
fn fragments_without_offsets_follow_each_other() {
    let trex = |id| make(b"trex", &[&words(&[0, id, 1, 10, 3, 0x1_0000])]);
    let mvex = make(b"mvex", &[&trex(1), &trex(2)]);
    let traks = [Parts::default().build(1), Parts::default().build(2)];
    let header = file(&[&traks[0], &traks[1], &mvex], &[]);

    // Two samples like the defaults, but the first is a key sample.
    let first = make(b"trun", &[&words(&[4, 2, 0])]);
    let second = make(b"trun", &[&words(&[0x200, 2, 7, 8])]);
    let traf = |id, trun: &[u8]| make(b"traf", &[&make(b"tfhd", &[&words(&[0, id])]), trun]);
    let unknown = traf(9, &make(b"trun", &[&words(&[0x200, 1, 100])]));
    let moof = make(b"moof", &[&traf(1, &first), &unknown, &traf(2, &second)]);

    let mut data = header.clone();
    let start = data.len() as u64;
    data.extend(&moof);
    let second_start = data.len() as u64;
    data.extend(&moof);
    data.extend([0; 200]);
    let reader = open(&data).unwrap();
    let expected = [
        (start, 3, 0, 0, 10, true),
        (start + 3, 3, 10, 10, 10, false),
        (second_start, 3, 20, 20, 10, true),
        (second_start + 3, 3, 30, 30, 10, false),
    ];
    assert_eq!(list(&reader.tracks()[0]), expected);
    let expected = [
        (start + 106, 7, 0, 0, 10, false),
        (start + 113, 8, 10, 10, 10, false),
    ];
    assert_eq!(list(&reader.tracks()[1])[..2], expected);
}

#[test]
fn rotation_and_language() {
    let one = 0x10000;
    let matrices = [
        ([one, 0, 0, 0, one], 0),
        ([0, one, 0, -one, 0], 90),
        ([-one, 0, 0, 0, -one], 180),
        ([0, -one, 0, one, 0], 270),
    ];
    for (values, expected) in matrices {
        let mut matrix = IDENTITY;
        matrix[..5].copy_from_slice(&values);
        let parts = Parts {
            matrix,
            ..Parts::default()
        };
        assert_eq!(track(&parts).rotation(), expected);
    }
    let languages = [
        (0x15c7, Some("eng")),
        (0x55c4, None),
        (0x7fff, None),
        (2, Some("ger")),
        (300, None),
    ];
    for (language, expected) in languages {
        let parts = Parts {
            language,
            ..Parts::default()
        };
        assert_eq!(track(&parts).language(), expected, "{language:#x}");
    }
}

#[test]
fn data_in_other_files_is_not_read() {
    let url = make(b"url ", &[&words(&[0]), b"other.mov\0"]);
    let dref = make(b"dref", &[&words(&[0, 1]), &url]);
    let parts = Parts {
        dinf: make(b"dinf", &[&dref]),
        table: simple_table(),
        ..Parts::default()
    };
    let data = file(&[&parts.build(1)], &[]);
    let result = open(&data).unwrap().read_sample(0, 0);
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
}

#[test]
fn what_is_not_a_movie_gives_an_error() {
    let error = |data: &[u8]| open(data).map(|_| ()).unwrap_err();
    assert!(matches!(error(&[]), Error::UnknownFormat));
    assert!(matches!(error(&[0; 100]), Error::UnknownFormat));
    let matroska = b"\x1a\x45\xdf\xa3\x01\0\0\0\0\0\0\x23\x42\x86\x81\x01";
    assert!(matches!(error(matroska), Error::UnknownFormat));
    let unfinished = make(b"ftyp", &[b"qt  "]);
    assert!(matches!(error(&unfinished), Error::NoMovie));
    assert!(matches!(error(&file(&[], &[])), Error::Invalid(_)));
    let compressed = file(&[&make(b"cmov", &[])], &[]);
    assert!(matches!(error(&compressed), Error::Unsupported(_)));
}

#[test]
fn a_damaged_track_does_not_hide_the_others() {
    let broken = Parts {
        timescale: 0,
        ..Parts::default()
    };
    let text = Parts {
        handler: b"text",
        ..Parts::default()
    };
    let data = file(&[&broken.build(1), &text.build(2)], &[]);
    let reader = open(&data).unwrap();
    assert_eq!(reader.tracks().len(), 1);
    assert_eq!(reader.tracks()[0].id(), 2);
    assert_eq!(reader.tracks()[0].kind(), TrackKind::Text);
}

#[test]
fn timed_text_tells_how_it_looks() {
    let start = [0, 0, 0, 0, 0, 0, 0, 1];
    // Flags, alignment, background, position, and the default style.
    let style: Vec<u8> = (1..=30).collect();
    let fonts = make(b"ftab", &[&[0, 1, 0, 1, 5], b"Serif"]);
    let rates = make(b"btrt", &[&[0; 12]]);
    let with_fonts = [&style[..], &fonts].concat();
    let cases = [
        (with_fonts.clone(), Some(&with_fonts)),
        // Other boxes are left out, wherever they are.
        (
            [&style[..], &rates, &fonts, &rates].concat(),
            Some(&with_fonts),
        ),
        ([&style[..], &rates].concat(), Some(&style)),
        (style.clone(), Some(&style)),
        // Damaged, but the text is still there.
        (style[..29].to_vec(), None),
        (Vec::new(), None),
    ];
    for handler in [b"sbtl", b"text"] {
        for (entry, expected) in &cases {
            let parts = Parts {
                handler,
                descriptions: make(b"tx3g", &[&start, entry]),
                ..Parts::default()
            };
            let data = file(&[&parts.build(1)], &[]);
            let mut files = vec![data.clone()];
            for format in [Format::Mp4, Format::Mov] {
                files.push(copy(&data, format).unwrap());
            }
            for data in files {
                // Copies have the whole entry as it was.
                let whole = make(b"tx3g", &[&start, entry]);
                assert!(data.windows(whole.len()).any(|window| window == whole));
                let reader = open(&data).unwrap();
                let track = &reader.tracks()[0];
                assert_eq!(track.kind(), TrackKind::Text);
                let description = &track.descriptions()[0];
                assert_eq!(description.codec(), Codec::Other);
                assert_eq!(description.config(), expected.map(|config| &config[..]));
                if expected.is_some() {
                    let table = description.extension(FourCc(*b"ftab"));
                    let has_table = expected == &Some(&with_fonts);
                    assert_eq!(table, has_table.then_some(&fonts[8..]));
                }
            }
        }
    }
}

#[test]
fn small_files_cannot_claim_many_samples() {
    let huge = i64::from(u32::MAX);
    let parts = Parts {
        table: [
            stsz(1, huge, &[]),
            table(b"stco", 1, &[0]),
            table(b"stsc", 3, &[1, huge, 1]),
        ]
        .concat(),
        ..Parts::default()
    };
    let data = file(&[&parts.build(1), &parts.build(2)], &[]);
    let reader = open(&data).unwrap();
    let counts = reader.tracks().iter().map(Track::sample_count);
    assert!(counts.sum::<usize>() <= data.len());

    let trex = make(b"trex", &[&words(&[0, 1, 1, 0, 0, 0])]);
    let trun = make(b"trun", &[&words(&[0, huge])]);
    let traf = make(b"traf", &[&make(b"tfhd", &[&words(&[0, 1])]), &trun]);
    let moof = make(b"moof", &[&traf]);
    let track = Parts::default().build(1);
    let data = file(&[&track, &make(b"mvex", &[&trex])], &moof);
    assert!(open(&data).unwrap().tracks()[0].sample_count() <= data.len());
    read_all(&data);
}

#[test]
fn wrong_number_of_bits_is_corrected() {
    // It says 32 bits, but two channels take up six bytes.
    let config = make(b"pcmC", &[&[0, 0, 0, 0, 1, 32]]);
    let parts = Parts {
        handler: b"soun",
        descriptions: sound_description(b"ipcm", 0, 2, 16, 8000, &config),
        table: [stsz(6, 3, &[]), simple_table()].concat(),
        ..Parts::default()
    };
    let track = track(&parts);
    let pcm = track.descriptions()[0].audio().unwrap().pcm.unwrap();
    assert_eq!((pcm.bits, pcm.is_big_endian), (24, false));
    assert_eq!(list(&track), [(50, 18, 0, 0, 300, true)]);
}
