//! Chapters: a text track that others refer to, or a `chpl` box.

use std::io::{Read, Seek};
use std::time::Duration;

use crate::boxes::Fields;
use crate::text::decode;
use crate::{Error, Reader, Result, TrackKind};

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

    fn chapters_of_track(&mut self, index: usize) -> Result<Vec<Chapter>> {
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
