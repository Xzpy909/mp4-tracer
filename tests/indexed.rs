//! Opens fragmented files with `Reader::open_indexed`, and compares them with
//! what `Reader::open` gives.

mod common;

use std::cell::Cell;
use std::io::{Cursor, Read, Result as IoResult, Seek, SeekFrom};
use std::rc::Rc;
use std::time::Duration;

use common::{CLIPS, Random, clip, clip_with_tags, make, words};
use mp4_tracer::{Format, Packet, Reader, Writer};

/// Counts the reads, and fails when there are none left.
struct Disk<'a> {
    data: Cursor<&'a [u8]>,
    reads: Rc<Cell<usize>>,
    left: Rc<Cell<usize>>,
}

impl Read for Disk<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        let left = self.left.get().checked_sub(1);
        self.left
            .set(left.ok_or_else(|| std::io::Error::other("no reads left"))?);
        self.reads.set(self.reads.get() + 1);
        self.data.read(buffer)
    }
}

impl Seek for Disk<'_> {
    fn seek(&mut self, to: SeekFrom) -> IoResult<u64> {
        self.data.seek(to)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum IndexKind {
    None,
    Sidx,
    Mfra,
    /// The times are much too late.
    LateMfra,
    /// The offsets are wrong.
    WrongMfra,
}

/// A file with pictures (id 1), sound (id 2) and text (id 3).
#[derive(Clone, Copy, Debug)]
struct Layout {
    index: IndexKind,
    /// Whether each track has its own fragments.
    is_split: bool,
    /// Whether fragments start at key pictures.
    starts_with_key: bool,
    has_times: bool,
    /// When everything starts, in seconds.
    start: i64,
    /// How many fragments have sound. Each takes a second.
    sound_seconds: i64,
    has_edits: bool,
}

const LAYOUT: Layout = Layout {
    index: IndexKind::Mfra,
    is_split: false,
    starts_with_key: true,
    has_times: true,
    start: 0,
    sound_seconds: SECONDS,
    has_edits: false,
};

const SECONDS: i64 = 100;
/// Units per second for each track.
const TIMESCALES: [i64; 3] = [100, 50, 10];

fn trak(id: i64, has_edits: bool) -> Vec<u8> {
    let (handler, format, fields) = match id {
        1 => (b"vide", b"avc1", 78),
        2 => (b"soun", b"mp4a", 28),
        _ => (b"text", b"text", 8),
    };
    let mut entry = vec![0; fields];
    entry[7] = 1;
    let stsd = make(b"stsd", &[&words(&[0, 1]), &make(format, &[&entry])]);
    let empty = |kind| make(kind, &[&words(&[0, 0, 0])]);
    let tables = [empty(b"stsz"), empty(b"stsc"), empty(b"stco")].concat();
    let minf = make(b"minf", &[&make(b"stbl", &[&stsd, &tables])]);
    let mdhd = [0, 0, 0, TIMESCALES[id as usize - 1], 0, 0];
    let hdlr = make(b"hdlr", &[&words(&[0, 0]), handler, &words(&[0, 0, 0])]);
    let mdia = make(b"mdia", &[&make(b"mdhd", &[&words(&mdhd)]), &hdlr, &minf]);
    let tkhd = [&[1, 0, 0, id][..], &[0; 17]].concat();
    // Pictures begin after 0.2 s of their times, as with B-frames.
    let elst = [0, 1, 0, 20, 0x1_0000];
    let edts = match has_edits && id == 1 {
        true => make(b"edts", &[&make(b"elst", &[&words(&elst)])]),
        false => Vec::new(),
    };
    make(b"trak", &[&make(b"tkhd", &[&words(&tkhd)]), &edts, &mdia])
}

/// Duration, size, flags and time offset of the samples in one second.
fn samples(id: i64, second: i64, layout: &Layout) -> Vec<[i64; 4]> {
    let key = |is_key: bool| if is_key { 0 } else { 0x1_0000 };
    match id {
        1 => {
            let first_key = if layout.starts_with_key { 0 } else { 3 };
            // The key pictures of some fragments are missing.
            let has_key = second % 7 != 5;
            let offsets = [20, 50, 20, 0, 10];
            let sample = |n: i64| {
                let is_key = has_key && n == first_key;
                let offset = if n == first_key {
                    20
                } else {
                    offsets[n as usize % 5]
                };
                [10, 1500 + n + second, key(is_key), offset]
            };
            (0..10).map(sample).collect()
        }
        2 if second < layout.sound_seconds => (0..5).map(|n| [10, 60 + n, 0, 0]).collect(),
        3 if second % 9 == 4 => vec![[10, 5, 0, 0]],
        _ => Vec::new(),
    }
}

fn build(layout: Layout) -> Vec<u8> {
    let traks: Vec<_> = (1..4).map(|id| trak(id, layout.has_edits)).collect();
    let trex = |id| make(b"trex", &[&words(&[0, id, 1, 0, 0, 0])]);
    let mvex = make(b"mvex", &[&[trex(1), trex(2), trex(3)].concat()]);
    let mvhd = make(b"mvhd", &[&words(&[0, 0, 0, 1000, 0])]);
    let moov = make(b"moov", &[&mvhd, &traks.concat(), &mvex]);
    let header = [make(b"ftyp", &[b"isom", &[0; 4]]), moov].concat();

    let mut fragments = Vec::new();
    // Where they start, and for which track, second and time.
    let mut entries: Vec<(i64, i64, i64)> = Vec::new();
    let mut sizes = Vec::new();
    for second in 0..SECONDS {
        let begin = fragments.len();
        let groups: &[&[i64]] = match layout.is_split {
            true => &[&[2], &[1], &[3]],
            false => &[&[1, 2, 3]],
        };
        for group in groups {
            let position = fragments.len() as i64;
            let has_samples = |id: &&i64| !samples(**id, second, &layout).is_empty();
            let ids: Vec<i64> = group.iter().filter(has_samples).copied().collect();
            if ids.is_empty() {
                continue;
            }
            let build_moof = |header_size: i64| {
                let mut offset = header_size + 8;
                let mut trafs = Vec::new();
                for &id in &ids {
                    let samples = samples(id, second, &layout);
                    let tfhd = make(b"tfhd", &[&words(&[0x2_0000, id])]);
                    let start = (layout.start + second) * TIMESCALES[id as usize - 1];
                    let tfdt = match layout.has_times {
                        true => make(b"tfdt", &[&words(&[0, start])]),
                        false => Vec::new(),
                    };
                    let trun = [0xf01, samples.len() as i64, offset];
                    let trun = make(b"trun", &[&words(&trun), &words(&samples.concat())]);
                    offset += samples.iter().map(|sample| sample[1]).sum::<i64>();
                    trafs.extend(make(b"traf", &[&tfhd, &tfdt, &trun]));
                }
                (make(b"moof", &[&trafs]), offset - header_size - 8)
            };
            let (moof, size) = build_moof(0);
            let (moof, _) = build_moof(moof.len() as i64);
            let byte = |n: i64| (n * 7 + second) as u8;
            fragments.extend(moof);
            fragments.extend(make(b"mdat", &[&(0..size).map(byte).collect::<Vec<_>>()]));
            entries.extend(ids.iter().map(|&id| (position, id, second)));
        }
        sizes.push((fragments.len() - begin) as i64);
    }

    match layout.index {
        IndexKind::None => [header, fragments].concat(),
        IndexKind::Sidx => {
            let start = [
                0,
                1,
                TIMESCALES[0],
                layout.start * TIMESCALES[0],
                0,
                SECONDS,
            ];
            let parts = sizes
                .iter()
                .flat_map(|&size| [size, TIMESCALES[0], 1 << 31]);
            let sidx = [&start[..], &parts.collect::<Vec<_>>()].concat();
            [header, make(b"sidx", &[&words(&sidx)]), fragments].concat()
        }
        IndexKind::Mfra | IndexKind::LateMfra | IndexKind::WrongMfra => {
            let mut tables = Vec::new();
            for id in 1..4 {
                let own = entries.iter().filter(|entry| entry.1 == id);
                let own = own.map(|&(position, _, second)| {
                    let mut time = (layout.start + second) * TIMESCALES[id as usize - 1];
                    let mut position = header.len() as i64 + position;
                    match layout.index {
                        IndexKind::LateMfra => time -= 1000.min(time),
                        IndexKind::WrongMfra => position += 100,
                        _ => {}
                    }
                    // One byte each for traf, trun and sample.
                    [&words(&[time, position])[..], &[1, 1, 1]].concat()
                });
                let own: Vec<_> = own.collect();
                let fields = words(&[0, id, 0, own.len() as i64]);
                tables.extend(make(b"tfra", &[&fields, &own.concat()]));
            }
            let size = tables.len() as i64 + 24;
            let mfro = make(b"mfro", &[&words(&[0, size])]);
            [header, fragments, make(b"mfra", &[&tables, &mfro])].concat()
        }
    }
}

type Source<'a> = Cursor<&'a [u8]>;

fn open_both(data: &[u8]) -> [Reader<Source<'_>>; 2] {
    [
        Reader::open(Cursor::new(data)).unwrap(),
        Reader::open_indexed(Cursor::new(data)).unwrap(),
    ]
}

fn packets<R: Read + Seek>(reader: &mut Reader<R>, count: usize) -> Vec<Packet> {
    let packets = std::iter::from_fn(|| reader.next_packet().unwrap());
    packets.take(count).collect()
}

fn assert_same(all: &[Packet], indexed: &[Packet], what: impl std::fmt::Debug) {
    let fields = |packet: &Packet| (packet.track, packet.sample, packet.shown.clone());
    for (all, indexed) in all.iter().zip(indexed) {
        assert_eq!(fields(all), fields(indexed), "{what:?}");
        assert!(all.data == indexed.data, "{what:?}");
    }
    assert_eq!(all.len(), indexed.len(), "{what:?}");
}

fn layouts() -> Vec<Layout> {
    use IndexKind::*;
    let mut layouts = Vec::new();
    for index in [None, Sidx, Mfra, LateMfra, WrongMfra] {
        for flags in 0..16 {
            let flag = |bit: u32| flags >> bit & 1 != 0;
            layouts.push(Layout {
                index,
                is_split: flag(0),
                starts_with_key: flag(1),
                start: if flag(2) { 5000 } else { 0 },
                has_edits: flag(3),
                ..LAYOUT
            });
        }
        layouts.push(Layout {
            index,
            has_times: false,
            ..LAYOUT
        });
    }
    layouts
}

#[test]
fn packets_are_the_same() {
    for layout in layouts() {
        let data = build(layout);
        let [mut all, mut indexed] = open_both(&data);
        assert_eq!(all.duration(), indexed.duration(), "{layout:?}");
        let durations = |reader: &Reader<_>| {
            let tracks = reader.tracks().iter();
            tracks.map(|track| track.duration()).collect::<Vec<_>>()
        };
        assert_eq!(durations(&all), durations(&indexed), "{layout:?}");
        let expected = packets(&mut all, usize::MAX);
        assert!(expected.len() > 1500);
        assert_same(&expected, &packets(&mut indexed, usize::MAX), layout);
    }
}

#[test]
fn seeks_are_the_same() {
    for layout in layouts() {
        let data = build(layout);
        let [mut all, mut indexed] = open_both(&data);
        for selected in [&[0][..], &[1], &[0, 1], &[0, 1, 2]] {
            all.select(selected);
            indexed.select(selected);
            assert_same(&packets(&mut all, 30), &packets(&mut indexed, 30), layout);
            for time in [
                50_000, 50_100, 3_333, 0, 99_990, 200_000, 77_777, 78_000, 55_010,
            ] {
                let time = Duration::from_millis(time + layout.start as u64 * 1000);
                all.seek(time);
                indexed.seek(time);
                let (all, indexed) = (packets(&mut all, 30), packets(&mut indexed, 30));
                assert_same(&all, &indexed, (layout, selected, time));
            }
        }
    }
}

#[test]
fn few_reads_are_necessary() {
    for (index, is_split) in [
        (IndexKind::Sidx, false),
        (IndexKind::Mfra, false),
        (IndexKind::Mfra, true),
    ] {
        let data = build(Layout {
            index,
            is_split,
            ..LAYOUT
        });
        let reads = Rc::new(Cell::new(0));
        let disk = Disk {
            data: Cursor::new(&data),
            reads: reads.clone(),
            left: Rc::new(Cell::new(usize::MAX)),
        };
        let mut reader = Reader::open_indexed(disk).unwrap();
        let count = reads.replace(0);
        assert!(count < 60, "{index:?}: {count}");
        reader.select(&[0, 1]);
        reader.seek(Duration::from_secs(50));
        reader.next_packet().unwrap().unwrap();
        assert!(reads.get() < 25, "{index:?}: {}", reads.get());
        assert!(reader.tracks()[0].sample_count() < 50);
    }
}

#[test]
fn sound_that_ends_early() {
    for index in [IndexKind::Sidx, IndexKind::Mfra] {
        let layout = Layout {
            index,
            sound_seconds: 40,
            ..LAYOUT
        };
        let data = build(layout);
        let [mut all, mut indexed] = open_both(&data);
        assert_eq!(all.duration(), indexed.duration());
        let expected = packets(&mut all, usize::MAX);
        assert_same(&expected, &packets(&mut indexed, usize::MAX), layout);
        // Here `open` returns the last sound, which is not of use.
        let mut indexed = Reader::open_indexed(Cursor::new(&data[..])).unwrap();
        indexed.seek(Duration::from_secs(80));
        let packets = packets(&mut indexed, usize::MAX);
        let first = packets.iter().find(|packet| packet.track == 0);
        assert_eq!(first.unwrap().sample.time, 7920);
        assert!(packets.iter().all(|packet| packet.track != 1));
        assert!(indexed.tracks()[0].sample_count() < 350);
    }
}

#[test]
fn everything_can_be_read_later() {
    for layout in layouts() {
        let data = build(layout);
        let [mut all, mut indexed] = open_both(&data);
        for reader in [&mut all, &mut indexed] {
            reader.seek(Duration::from_secs(layout.start as u64 + 60));
            packets(reader, 100);
        }
        indexed.read_all_fragments().unwrap();
        for (all, indexed) in all.tracks().iter().zip(indexed.tracks()) {
            assert!(all.samples().eq(indexed.samples()), "{layout:?}");
        }
        assert_same(&packets(&mut all, 50), &packets(&mut indexed, 50), layout);
        // Also right after a seek.
        let [mut all, mut indexed] = open_both(&data);
        for reader in [&mut all, &mut indexed] {
            reader.seek(Duration::from_secs(layout.start as u64 + 60));
        }
        indexed.read_all_fragments().unwrap();
        assert_same(&packets(&mut all, 50), &packets(&mut indexed, 50), layout);
    }
}

#[test]
fn copies_are_complete() {
    let data = build(LAYOUT);
    let copies = open_both(&data).map(|mut reader| {
        let mut writer = Writer::new(Cursor::new(Vec::new()), Format::Mp4).unwrap();
        writer.copy(&mut reader, &[0]).unwrap();
        writer.finish().unwrap().into_inner()
    });
    assert!(copies[0] == copies[1]);
}

#[test]
fn failed_reads_can_be_repeated() {
    for index in [IndexKind::Sidx, IndexKind::Mfra] {
        let data = build(Layout { index, ..LAYOUT });
        let mut expected = Reader::open(Cursor::new(&data[..])).unwrap();
        let left = Rc::new(Cell::new(usize::MAX));
        let disk = Disk {
            data: Cursor::new(&data),
            reads: Rc::default(),
            left: left.clone(),
        };
        let mut reader = Reader::open_indexed(disk).unwrap();
        // The data of a sample is skipped after an error, but no fragment is.
        reader.select(&[]);
        for time in [70, 20, 90] {
            let time = Duration::from_secs(time);
            for reads in 0..20 {
                reader.select(&[0, 1]);
                reader.seek(time);
                left.set(reads);
                let result = reader.next_packet();
                left.set(usize::MAX);
                if result.is_err() {
                    reader.next_packet().unwrap().unwrap();
                }
            }
            reader.seek(time);
            expected.select(&[0, 1]);
            expected.seek(time);
            let packets = packets(&mut reader, 100);
            assert_same(&self::packets(&mut expected, 100), &packets, time);
        }
    }
}

#[test]
fn other_files_are_opened_as_usual() {
    let mut clips = CLIPS.map(clip).to_vec();
    clips.push(clip_with_tags());
    for data in clips {
        let [mut all, mut indexed] = open_both(&data);
        assert_eq!(all.chapters().unwrap(), indexed.chapters().unwrap());
        for (all, indexed) in all.tracks().iter().zip(indexed.tracks()) {
            assert!(all.samples().eq(indexed.samples()));
        }
        let expected = packets(&mut all, usize::MAX);
        assert_same(&expected, &packets(&mut indexed, usize::MAX), "clip");
    }
}

#[test]
fn damaged_files_do_not_panic() {
    let layouts = layouts();
    let files: Vec<_> = layouts.iter().map(|layout| build(*layout)).collect();
    for seed in 1..400 {
        let mut random = Random((seed * 0x9e37_79b9) | 1);
        let mut data = files[random.below(files.len())].clone();
        random.damage(&mut data);
        let Ok(mut reader) = Reader::open_indexed(Cursor::new(&data[..])) else {
            continue;
        };
        for time in [0, 60, 30, 1000] {
            reader.seek(Duration::from_secs(time));
            for _ in 0..50 {
                let _ = reader.next_packet();
            }
        }
        let _ = reader.read_all_fragments();
    }
}
