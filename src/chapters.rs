//! Chapters: a text track that others refer to, or a `chpl` box.

use std::io::{Read, Seek};
use std::time::Duration;

use crate::boxes::{Fields, put_box, put_u32s};
use crate::entry::Entry;
use crate::text::{cut, decode};
use crate::writer::IDENTITY;
use crate::{Error, Format, Reader, Result, SampleInfo, TrackKind, TrackSettings};

/// The most chapters that are read. Damaged edits could repeat them endlessly.
const MAX_CHAPTERS: usize = 1 << 16;

/// A named part of a file, to jump to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Chapter {
    /// When it starts.
    pub start: Duration,
    /// When it ends. Mostly that is where the next one starts.
    pub end: Duration,
    /// Its name, which can be empty.
    pub title: String,
}

/// Reads a `chpl` box, which Nero came up with: start and title of each.
pub(crate) fn parse_chpl(mut chpl: Fields) -> Vec<(Duration, String)> {
    let mut chapters = Vec::new();
    let mut read = || {
        let (version, _) = chpl.version()?;
        if version > 0 {
            chpl.u32()?;
        }
        for _ in 0..chpl.u8()? {
            // In units of 100 ns.
            let start = chpl.u64()?;
            let start = Duration::new(start / 10_000_000, (start % 10_000_000) as u32 * 100);
            let size = chpl.u8()?;
            chapters.push((start, decode(chpl.take(size.into())?)));
        }
        Ok::<_, Error>(())
    };
    // What comes before a damaged one is still good.
    let _ = read();
    chapters.sort_by_key(|chapter| chapter.0);
    chapters
}

impl Chapter {
    /// A chapter from one time to another.
    pub fn new(start: Duration, end: Duration, title: impl Into<String>) -> Chapter {
        let title = title.into();
        Chapter { start, end, title }
    }
}

/// Adds a `chpl` box, as long as there is room in it.
pub(crate) fn put_chpl(out: &mut Vec<u8>, chapters: &[Chapter]) {
    let chapters = &chapters[..chapters.len().min(u8::MAX.into())];
    put_box(out, b"chpl", |out| {
        put_u32s(out, &[1 << 24, 0]);
        out.push(chapters.len() as u8);
        for chapter in chapters {
            let start = u64::try_from(chapter.start.as_nanos() / 100);
            out.extend(start.unwrap_or(u64::MAX).to_be_bytes());
            let title = cut(&chapter.title, u8::MAX.into());
            out.push(title.len() as u8);
            out.extend(title.bytes());
        }
    });
}

/// Units per second in the text tracks that this writes.
const TIMESCALE: u32 = 1000;

/// The latest time in a new file, so that times fit in 32 bits.
pub(crate) const MAX_TIME: Duration = Duration::from_millis(1 << 31);

/// Settings of a text track for chapters.
pub(crate) fn chapter_track(format: Format) -> (TrackSettings, Entry) {
    let mut header = Vec::new();
    put_box(&mut header, b"gmhd", |out| {
        // Copies the text over what is below, which nobody sees.
        put_box(out, b"gmin", |out| {
            out.extend([0, 0, 0, 0, 0, 0x40, 0x80, 0, 0x80, 0, 0x80, 0, 0, 0, 0, 0]);
        });
        put_box(out, b"text", |out| {
            put_u32s(out, &[0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000]);
        });
    });
    let mut contents = vec![0; 51];
    // The data is in this file, and the text is in the middle.
    contents[7] = 1;
    contents[15] = 1;
    let settings = TrackSettings {
        kind: TrackKind::Text,
        timescale: TIMESCALE,
        language: *b"und",
        is_enabled: false,
        name: None,
        matrix: IDENTITY,
        placement: [0; 6],
        size: [0; 2],
        origin: Some((format, *b"text", header)),
        descriptions: Vec::new(),
    };
    let entry = Entry {
        format: *b"text",
        contents,
        table_version: 0,
        units: None,
    };
    (settings, entry)
}

/// The samples of a text track. All start before `end`.
pub(crate) fn chapter_samples(
    chapters: &[Chapter],
    end: Duration,
) -> impl Iterator<Item = (SampleInfo, Vec<u8>)> {
    // Boxes after the text say how it is coded: UTF-8.
    const ENCODING: &[u8] = b"\0\0\0\x0cencd\x08\0\x01\0";

    let time = |time: Duration| ((time.as_nanos() + 500_000) / 1_000_000) as i64;
    chapters.iter().map(move |chapter| {
        let start = time(chapter.start);
        let duration = time(chapter.end.min(end)) - start;
        let title = cut(&chapter.title, u16::MAX.into());
        let size = (title.len() as u16).to_be_bytes();
        let info = SampleInfo::new(start, u32::try_from(duration).unwrap_or(0));
        (info, [&size, title.as_bytes(), ENCODING].concat())
    })
}

impl<R: Read + Seek> Reader<R> {
    /// Reads the chapters. If there are none, the list is empty.
    ///
    /// There are two ways to store them. If a file has both, this takes the text
    /// track, because the other one cannot have more than 255 chapters. For the
    /// track itself see [`Track::is_chapters`](crate::Track::is_chapters).
    ///
    /// This does not change what [`Reader::next_packet`] returns next.
    pub fn chapters(&mut self) -> Result<Vec<Chapter>> {
        if let Some(track) = self.chapter_track() {
            self.read_all_fragments()?;
            let chapters = self.chapters_of_track(track)?;
            if !chapters.is_empty() {
                return Ok(chapters);
            }
        }
        let duration = self.duration();
        let starts = self.short_chapters.iter().map(|chapter| chapter.0);
        let ends = starts.skip(1).chain([duration]);
        let chapters = self.short_chapters.iter().zip(ends);
        let chapters = chapters.map(|((start, title), end)| Chapter {
            start: *start,
            end: end.max(*start),
            title: title.clone(),
        });
        Ok(chapters.collect())
    }

    /// The text track that the first possible track refers to.
    fn chapter_track(&self) -> Option<usize> {
        let tracks = self.tracks();
        // Only enabled ones should count.
        let enabled = tracks.iter().filter(|track| track.is_enabled());
        let others = tracks.iter().filter(|track| !track.is_enabled());
        let mut ids = enabled.chain(others).flat_map(|track| &track.chapter_ids);
        ids.find_map(|&id| {
            let is_wanted =
                |track: &crate::Track| track.id() == id && track.kind() == TrackKind::Text;
            tracks.iter().position(is_wanted)
        })
    }

    pub(crate) fn chapters_of_track(&mut self, index: usize) -> Result<Vec<Chapter>> {
        /// Most of a sample can only be how the text looks.
        const MAX_SIZE: u32 = 2 + u16::MAX as u32;

        let mut chapters = Vec::new();
        let mut data = Vec::new();
        let mut position = self.tracks()[index].first_position();
        while let Some(presented) = self.tracks()[index].presented(&mut position) {
            position.index += 1;
            let Some(shown) = presented.shown else {
                continue;
            };
            let sample = presented.sample;
            let size = sample.size.min(MAX_SIZE).into();
            let title = match self.source.read_to(sample.offset, size, &mut data) {
                Ok(()) => title(&data),
                Err(error @ Error::Io(_)) => return Err(error),
                // At least the time is known.
                Err(_) => String::new(),
            };
            let track = &self.tracks()[index];
            let time = |time| Duration::from_nanos(track.nanoseconds(time).max(0) as u64);
            chapters.push(Chapter {
                start: time(shown.start),
                end: time(shown.end),
                title,
            });
            if chapters.len() == MAX_CHAPTERS {
                break;
            }
        }
        Ok(chapters)
    }
}

/// Reads a sample of a text track: a size and the text. Boxes that say how it
/// looks can come after it.
fn title(sample: &[u8]) -> String {
    let mut fields = Fields(sample);
    let size = fields.u16().unwrap_or(0);
    let size = fields.0.len().min(size.into());
    decode(&fields.0[..size])
}
