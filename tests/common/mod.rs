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
    for _ in 0..total {
        count += usize::from(matches!(reader.next_packet(), Ok(Some(_))));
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
