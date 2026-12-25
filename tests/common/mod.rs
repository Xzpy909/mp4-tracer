//! Helpers for the tests.

#![allow(dead_code)]

use std::io::Cursor;

use mp4_tracer::{Format, Reader, Result, Writer};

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
    assert_eq!(writer.copy(&mut reader, &all)?, all);
    Ok(writer.finish()?.into_inner())
}

/// Replaces the edit lists of a file that has its header at the end.
pub fn replace_edits(data: &[u8], edits: &[&[(u32, i32)]]) -> Vec<u8> {
    fn make(kind: &[u8], contents: &[u8]) -> Vec<u8> {
        let size = contents.len() as u32 + 8;
        [&size.to_be_bytes(), kind, contents].concat()
    }
    /// Replaces each box in some contents.
    fn map(mut data: &[u8], mut change: impl FnMut(&[u8], &[u8]) -> Vec<u8>) -> Vec<u8> {
        let mut out = Vec::new();
        while !data.is_empty() {
            let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            out.extend(change(&data[4..8], &data[8..size]));
            data = &data[size..];
        }
        out
    }
    let mut edits = edits.iter();
    let mut change_track = |trak: &[u8]| {
        let edits = edits.next().unwrap();
        let mut elst = [0, edits.len() as u32].map(u32::to_be_bytes).concat();
        for (duration, start) in *edits {
            elst.extend(duration.to_be_bytes());
            elst.extend(start.to_be_bytes());
            elst.extend(0x1_0000u32.to_be_bytes());
        }
        let edts = make(b"edts", &make(b"elst", &elst));
        map(trak, |kind, contents| match kind {
            b"edts" => edts.clone(),
            _ => make(kind, contents),
        })
    };
    map(data, |kind, contents| match kind {
        b"moov" => {
            let moov = map(contents, |kind, contents| match kind {
                b"trak" => make(kind, &change_track(contents)),
                _ => make(kind, contents),
            });
            make(kind, &moov)
        }
        _ => make(kind, contents),
    })
}

/// A clip with several edits: a part from the middle, a pause, and then all from
/// the start.
pub fn clip_with_edits() -> Vec<u8> {
    let video = [(300, 9000), (100, -1), (1000, 1024)];
    let sound = [(300, 9000), (1100, 1024)];
    replace_edits(&clip("clip.mp4"), &[&video, &sound])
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
