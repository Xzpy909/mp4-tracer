//! Helpers for the tests.

#![allow(dead_code)]

use std::io::Cursor;

use mp4_tracer::{Format, Reader, Result, TrackKind, Writer};

pub const CLIPS: [&str; 3] = ["clip.mp4", "clip-fragments.mp4", "clip-pcm.mov"];

pub fn clip(name: &str) -> Vec<u8> {
    let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    std::fs::read(format!("{directory}/{name}")).unwrap()
}

pub fn open(data: &[u8]) -> Result<Reader<Cursor<&[u8]>>> {
    Reader::open(Cursor::new(data))
}

/// Copies all tracks to a new file.
pub fn copy(data: &[u8], format: Format) -> Result<Vec<u8>> {
    let mut reader = open(data)?;
    let all: Vec<_> = (0..reader.tracks().len()).collect();
    let mut writer = Writer::new(Cursor::new(Vec::new()), format)?;
    let mut next = 0..;
    let new = reader.tracks().iter().map(|track| {
        let is_names = track.is_chapters() && track.kind() == TrackKind::Text;
        if is_names { None } else { next.next() }
    });
    let new: Vec<Option<usize>> = new.collect();
    assert_eq!(writer.copy(&mut reader, &all)?, new);
    Ok(writer.finish()?.into_inner())
}

/// A box with contents made of several parts.
pub fn make(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let contents = parts.concat();
    let mut data = (contents.len() as u32 + 8).to_be_bytes().to_vec();
    data.extend(kind);
    data.extend(contents);
    data
}

/// Numbers with 32 bits.
pub fn words(values: &[i64]) -> Vec<u8> {
    let bytes = values.iter().map(|&value| (value as u32).to_be_bytes());
    bytes.flatten().collect()
}

/// Replaces each box in some contents.
pub fn map_boxes(mut data: &[u8], mut change: impl FnMut(&[u8; 4], &[u8]) -> Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        out.extend(change(data[4..8].try_into().unwrap(), &data[8..size]));
        data = &data[size..];
    }
    out
}

/// Changes the contents of `moov` in a file that has it at the end.
pub fn change_movie(data: &[u8], change: impl Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    map_boxes(data, |kind, contents| match kind {
        b"moov" => make(kind, &[&change(contents)]),
        _ => make(kind, &[contents]),
    })
}

/// Replaces the edit lists of a file that has its header at the end.
pub fn replace_edits(data: &[u8], edits: &[&[(u32, i32)]]) -> Vec<u8> {
    change_movie(data, |moov| {
        let mut edits = edits.iter();
        map_boxes(moov, |kind, contents| {
            if kind != b"trak" {
                return make(kind, &[contents]);
            }
            let edits = edits.next().unwrap();
            let mut elst = words(&[0, edits.len() as i64]);
            for &(duration, start) in *edits {
                elst.extend(words(&[duration.into(), start.into(), 0x1_0000]));
            }
            let edts = make(b"edts", &[&make(b"elst", &[&elst])]);
            let trak = map_boxes(contents, |kind, contents| match kind {
                b"edts" => edts.clone(),
                _ => make(kind, &[contents]),
            });
            make(kind, &[&trak])
        })
    })
}

/// A clip with several edits: a part from the middle, a pause, and then all from
/// the start.
pub fn clip_with_edits() -> Vec<u8> {
    let video = [(300, 9000), (100, -1), (1000, 1024)];
    let sound = [(300, 9000), (1100, 1024)];
    replace_edits(&clip("clip.mp4"), &[&video, &sound])
}

/// The files to damage.
pub fn clips_to_damage() -> Vec<Vec<u8>> {
    let mut clips = CLIPS.map(clip).to_vec();
    clips.push(clip_with_edits());
    clips.push(clip_with_tags());
    clips
}

/// A box as in `ilst`.
pub fn tag(kind: &[u8; 4], data_type: i64, value: &[u8]) -> Vec<u8> {
    make(kind, &[&make(b"data", &[&words(&[data_type, 0]), value])])
}

/// A clip with tags, a cover, and chapters stored in both ways. The names are
/// different, to tell which is which.
pub fn clip_with_tags() -> Vec<u8> {
    let ilst = [
        tag(b"\xa9nam", 1, b"Moonforge"),
        tag(b"covr", 13, b"\xff\xd8\xff\xe0"),
        tag(b"trkn", 0, &[0, 0, 0, 3, 0, 12, 0, 0]),
    ];
    let meta = make(
        b"meta",
        &[
            &[0; 4],
            &make(b"hdlr", &[&[0; 8], b"mdirappl", &[0; 9]]),
            &make(b"ilst", &[&ilst.concat()]),
        ],
    );
    let mut chpl = vec![1, 0, 0, 0, 0, 0, 0, 0, 2];
    for (start, title) in [(4_000_000u64, "Two"), (0, "One")] {
        chpl.extend(start.to_be_bytes());
        chpl.push(title.len() as u8);
        chpl.extend(title.bytes());
    }
    let udta = make(b"udta", &[&meta, &make(b"chpl", &[&chpl])]);
    add_chapter_track(&clip("clip.mp4"), &udta, &[b"First", b"", b"M\x9anch"])
}

/// Adds a track with chapters of 0.3 s to a file with its header at the end, and
/// more to `moov`.
pub fn add_chapter_track(data: &[u8], more: &[u8], titles: &[&[u8]]) -> Vec<u8> {
    let count = titles.len() as i64;
    let samples = titles.iter().map(|title| {
        let size = (title.len() as u16).to_be_bytes();
        // How the text looks comes after it.
        [&size, *title, b"\0\0\0\x0cencd\0\0\x01\0"].concat()
    });
    let samples: Vec<_> = samples.collect();
    let sizes: Vec<_> = samples.iter().map(|sample| sample.len() as i64).collect();
    let build = |offset| {
        let tkhd = [&[0, 0, 0, 9][..], &[0; 17]].concat();
        let hdlr = make(b"hdlr", &[&[0; 8], b"text", &[0; 13]]);
        let stbl = [
            make(b"stsd", &[&words(&[0, 1]), &make(b"text", &[&[0; 8]])]),
            make(b"stts", &[&words(&[0, 1, count, 300])]),
            make(b"stsz", &[&words(&[0, 0, count]), &words(&sizes)]),
            make(b"stsc", &[&words(&[0, 1, 1, count, 1])]),
            make(b"stco", &[&words(&[0, 1, offset])]),
        ];
        let mdia = [
            make(b"mdhd", &[&words(&[0, 0, 0, 1000, 0, 0])]),
            hdlr,
            make(b"minf", &[&make(b"stbl", &[&stbl.concat()])]),
        ];
        let trak = make(
            b"trak",
            &[
                &make(b"tkhd", &[&words(&tkhd)]),
                &make(b"mdia", &[&mdia.concat()]),
            ],
        );
        let tref = make(b"tref", &[&make(b"chap", &[&words(&[9])])]);
        change_movie(data, |moov| {
            let moov = map_boxes(moov, |kind, contents| match kind {
                b"trak" => make(kind, &[contents, &tref]),
                b"udta" => Vec::new(),
                _ => make(kind, &[contents]),
            });
            [&moov, &trak, more].concat()
        })
    };
    let offset = build(0).len() as i64 + 8;
    [build(offset), make(b"mdat", &[&samples.concat()])].concat()
}

pub fn crc32(data: &[u8]) -> u32 {
    let step = |crc: u32, _| crc >> 1 ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 };
    !data
        .iter()
        .fold(!0, |crc, &byte| (0..8).fold(crc ^ u32::from(byte), step))
}

/// Goes through everything there is in a file, like a player would. Returns
/// the number of samples that could be read.
pub fn read_all(data: &[u8]) -> usize {
    let Ok(mut reader) = open(data) else {
        return 0;
    };
    reader.duration();
    let _ = reader.chapters();
    let mut total = 0;
    for track in reader.tracks() {
        total += track.sample_count();
        track.language();
        track.rotation();
        track.key_sample_at(track.duration() as i64 / 2);
    }
    let mut count = 0;
    // Edits can repeat samples, but these files have few of them.
    for _ in 0..=20 * total {
        match reader.next_packet() {
            Ok(Some(_)) => count += 1,
            Ok(None) => break,
            Err(_) => {}
        }
    }
    assert!(matches!(reader.next_packet(), Ok(None)));
    reader.seek(reader.duration() / 2);
    let _ = reader.next_packet();
    count
}

/// Pseudo-random numbers (xorshift).
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    /// Damages a file in one of several ways.
    pub fn damage(&mut self, data: &mut Vec<u8>) {
        const VALUES: [u8; 6] = [0, 1, 0x7f, 0x80, 0xfe, 0xff];
        for _ in 0..=self.below(4) {
            if data.len() < 16 {
                return;
            }
            let at = self.below(data.len() - 8);
            match self.below(6) {
                0 => data[at] = self.below(256) as u8,
                1 => data[at] ^= 1 << self.below(8),
                2 => {
                    let value = VALUES[self.below(VALUES.len())];
                    data[at..at + 4].fill(value);
                }
                3 => {
                    let end = (at + 1 + self.below(64)).min(data.len());
                    data.drain(at..end);
                }
                4 => {
                    let end = (at + 1 + self.below(64)).min(data.len());
                    let copy = data[at..end].to_vec();
                    let to = self.below(data.len());
                    data.splice(to..to, copy);
                }
                _ if self.below(8) == 0 => data.truncate(at),
                _ => {}
            }
        }
    }
}
