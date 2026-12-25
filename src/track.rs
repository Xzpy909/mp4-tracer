//! `trak`: a track and the samples in it.

use std::ops::Range;
use std::time::Duration;

use crate::boxes::{Fields, boxes, find, need, put_box};
use crate::description::{SampleDescription, Units};
use crate::samples::Samples;
use crate::table::{SampleTable, add_table};
use crate::text::decode;
use crate::{Error, FourCc, Result};

/// The most samples that a file may have, which is about three days of video
/// with 60 pictures per second. This limits the memory that a damaged file can
/// take up.
pub(crate) const MAX_SAMPLES: u64 = 1 << 24;

/// About how many points in time go into a block of uncompressed audio.
const BLOCK_FRAMES: u32 = 1024;

/// How long before a part of a compressed sound track to start decoding, as a
/// fraction of a second. The first packets do not give the right sound yet. Opus
/// needs the most of the common codecs, with 80 ms.
const PREROLL: i64 = 10;

/// A picture, a packet of audio, or whatever else a track is made of.
///
/// All times are in units of the track, see [`Track::timescale`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sample {
    /// Where the data is in the file.
    pub offset: u64,
    /// Size of the data in bytes.
    pub size: u32,
    /// When to present it. A sample with a negative time comes before the start
    /// and is only there because others need it to be decoded.
    pub time: i64,
    /// When to decode it. Samples are in this order.
    pub decode_time: i64,
    /// How long it lasts.
    pub duration: u32,
    /// Whether decoding can start here.
    pub is_key: bool,
    /// Index of its description in [`Track::descriptions`].
    pub description: u32,
}

/// What a track contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Subtitles, captions, and other text such as chapter names.
    Text,
    /// Something else, with the type of its handler in the file.
    Other(FourCc),
}

/// Presents a part of a track at some time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Edit {
    /// How long the part is, in units of the movie: [`Track::movie_timescale`].
    /// In a fragmented file, 0 means up to the end.
    pub duration: u64,
    /// Where it starts, in units of the track and before any edit is applied.
    /// `None` presents nothing for the duration.
    pub start: Option<u64>,
    /// The speed, where 0x10000 is normal.
    pub rate: i32,
}

/// One of the streams in a file.
#[derive(Debug, Clone)]
pub struct Track {
    id: u32,
    kind: TrackKind,
    is_enabled: bool,
    name: Option<String>,
    /// Tracks with chapters for this one.
    pub(crate) chapter_ids: Vec<u32>,
    /// Whether others have this one in that list.
    pub(crate) is_chapters: bool,
    pub(crate) appearance: Appearance,
    matrix: [i32; 9],
    language: Option<[u8; 3]>,
    timescale: u32,
    movie_timescale: u32,
    edits: Vec<Edit>,
    /// Added to the times in the file.
    pub(crate) shift: i64,
    pub(crate) descriptions: Vec<SampleDescription>,
    samples: Samples,
    /// Decoding time after the last sample, as in the file.
    pub(crate) end: i64,
    /// Whether a fragment told when its samples are.
    pub(crate) is_placed: bool,
    /// What to present, in this order. There is always at least one.
    parts: Vec<Part>,
    /// Whether the last part goes on up to the end.
    pub(crate) is_open: bool,
    /// Presentation time after all samples.
    pub(crate) media_end: i64,
    /// The smallest and the largest time from decoding to presentation.
    min_time_offset: i64,
    max_time_offset: i64,
    /// Whether the decoding times never go back.
    is_sorted: bool,
    /// That of the last sample.
    last_time: i64,
}

/// A part of a track to present, from one of its edits.
#[derive(Debug, Clone, Copy)]
struct Part {
    /// When to present it, up to `end`. `i64::MIN` presents all samples.
    start: i64,
    end: i64,
    /// What to add to the times of samples.
    offset: i64,
}

impl Part {
    /// When a sample is presented, or `None` if it is only there for others.
    /// `sample` already has its time in this part.
    fn shown(&self, sample: &Sample) -> Option<Range<i64>> {
        let end = sample.time.saturating_add(sample.duration.into());
        let is_before = sample.time < self.start && end <= self.start;
        let is_shown = !is_before && sample.time < self.end;
        is_shown.then(|| sample.time.max(self.start)..end.min(self.end))
    }
}

/// A place in what a track presents.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Position {
    part: usize,
    /// Index of the next sample.
    pub index: usize,
    /// Index after the last sample that the part needs. This is `usize::MAX` if
    /// it needs all of them.
    end: usize,
}

/// A sample with its time in the part that it is for.
pub(crate) struct Presented {
    pub index: usize,
    pub sample: Sample,
    pub shown: Option<Range<i64>>,
    /// When it is due, to put samples of several tracks in order.
    pub due: i64,
}

/// What only matters for writing the track to another file.
#[derive(Debug, Clone)]
pub(crate) struct Appearance {
    /// The type of the handler.
    pub handler: [u8; 4],
    /// The first box in `minf`, such as `vmhd`. Empty if there is none.
    pub media_header: Vec<u8>,
    /// Layer, alternate group and volume, as in `tkhd`.
    pub placement: [u8; 6],
    /// Width and height to show it with, with 16 bits after the point.
    pub size: [u32; 2],
}

/// How many samples may still be added.
pub(crate) struct Budget(u64);

impl Budget {
    pub fn new(file_length: u64) -> Budget {
        // Each takes up at least a byte, in the file or in its header.
        Budget(file_length.min(MAX_SAMPLES))
    }
}

/// Samples that are alike and follow each other.
#[derive(Clone, Copy)]
pub(crate) struct Run {
    pub offset: u64,
    /// How many there are.
    pub count: u32,
    /// Size of each.
    pub size: u32,
    /// Duration of each.
    pub duration: u32,
    /// What to add to the decoding time for the time of presentation.
    pub time_offset: i32,
    pub is_key: bool,
    pub description: u32,
}

impl Track {
    pub(crate) fn parse(trak: Fields, movie_timescale: u32, budget: &mut Budget) -> Result<Track> {
        let mut tkhd = need(trak, &[b"tkhd"])?;
        let (version, flags) = tkhd.version()?;
        tkhd.time(version)?;
        tkhd.time(version)?;
        let id = tkhd.u32()?;
        tkhd.u32()?;
        tkhd.time(version)?;
        tkhd.take(8)?;
        let placement = tkhd.array()?;
        tkhd.take(2)?;
        let mut matrix = [0; 9];
        for value in &mut matrix {
            *value = tkhd.i32()?;
        }
        let size = [tkhd.u32().unwrap_or(0), tkhd.u32().unwrap_or(0)];

        let mut mdhd = need(trak, &[b"mdia", b"mdhd"])?;
        let (version, _) = mdhd.version()?;
        mdhd.time(version)?;
        mdhd.time(version)?;
        let timescale = mdhd.u32()?;
        if timescale == 0 {
            return Err(Error::Invalid("the timescale of a track is 0"));
        }
        mdhd.time(version)?;
        let language = mdhd.u16().ok().and_then(language);

        let mut hdlr = need(trak, &[b"mdia", b"hdlr"])?;
        hdlr.take(8)?;
        let handler = hdlr.array()?;
        let kind = match &handler {
            b"vide" => TrackKind::Video,
            b"soun" => TrackKind::Audio,
            b"text" | b"sbtl" | b"subt" | b"clcp" => TrackKind::Text,
            _ => TrackKind::Other(FourCc(handler)),
        };

        let edits = match find(trak, &[b"edts", b"elst"]) {
            Some(elst) => edits(elst).unwrap_or_default(),
            None => Vec::new(),
        };
        let name = find(trak, &[b"udta", b"name"]).map(|name| decode(name.0));
        let name = name.filter(|name| !name.is_empty());
        let mut chapter_ids = Vec::new();
        if let Some(mut chap) = find(trak, &[b"tref", b"chap"]) {
            while let Some(id) = chap.u32().ok().filter(|_| chapter_ids.len() < 16) {
                chapter_ids.push(id);
            }
        }
        let external = match find(trak, &[b"mdia", b"minf", b"dinf", b"dref"]) {
            Some(dref) => external_references(dref).unwrap_or_default(),
            None => Vec::new(),
        };
        let minf = need(trak, &[b"mdia", b"minf"])?;
        let mut media_header = Vec::new();
        let mut headers = boxes(minf.0);
        if let Some((kind, contents)) = headers.find(|(kind, _)| is_media_header(kind)) {
            put_box(&mut media_header, &kind, |out| out.extend(contents.0));
        }
        let table = need(minf, &[b"stbl"])?;
        let stsd = need(table, &[b"stsd"])?;
        let mut track = Track {
            id,
            kind,
            is_enabled: flags & 1 != 0,
            name,
            chapter_ids,
            is_chapters: false,
            appearance: Appearance {
                handler,
                media_header,
                placement,
                size,
            },
            matrix,
            language,
            timescale,
            movie_timescale,
            shift: shift(&edits, timescale, movie_timescale),
            edits,
            descriptions: SampleDescription::parse_all(stsd, &handler, &external)?,
            samples: Samples::default(),
            end: 0,
            is_placed: false,
            parts: Vec::new(),
            is_open: true,
            media_end: i64::MIN,
            min_time_offset: i64::MAX,
            max_time_offset: i64::MIN,
            is_sorted: true,
            last_time: i64::MIN,
        };
        // It is empty in fragmented files, and sometimes parts are missing.
        if let Ok(table) = SampleTable::new(table) {
            if let Some(size) = table.constant_size() {
                for description in &mut track.descriptions {
                    description.correct_size(size);
                }
            }
            add_table(&mut track, table, budget);
        }
        Ok(track)
    }

    /// Finds out what to present, after all samples were added.
    pub(crate) fn complete(&mut self, is_fragmented: bool) {
        self.samples.shrink();
        // Fragments come after what the header knows of.
        let last = self.edits.last();
        self.is_open = is_fragmented || last.is_none_or(|edit| edit.duration == 0);

        // The others cannot be searched for the start of a part.
        if self.is_sorted {
            self.parts = self.find_parts();
        }
        if self.parts.is_empty() {
            // All of them, but not what the first edit leaves out at the start.
            let start = self.edits.iter().find_map(|edit| edit.start);
            let start = start.map(|start| (start as i64).saturating_add(self.shift));
            self.parts.push(Part {
                start: start.unwrap_or(i64::MIN),
                end: i64::MAX,
                offset: 0,
            });
        }
    }

    fn find_parts(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        // In units of the movie.
        let mut time = 0u64;
        for (index, edit) in self.edits.iter().enumerate() {
            let is_last = index + 1 == self.edits.len();
            let start = self.movie_time(time, false);
            time = time.saturating_add(edit.duration);
            let end = match is_last {
                true if self.is_open => i64::MAX,
                // Up, so that the end does not get lost.
                _ => self.movie_time(time, is_last),
            };
            let Some(media_start) = edit.start else {
                continue;
            };
            let media_start = (media_start as i64).saturating_add(self.shift);
            if start < end && media_start < self.media_end {
                parts.push(Part {
                    start,
                    end,
                    offset: start.saturating_sub(media_start),
                });
            }
        }
        parts
    }

    /// Converts a time from units of the movie.
    fn movie_time(&self, time: u64, rounds_up: bool) -> i64 {
        let scale = u128::from(self.movie_timescale);
        let time = u128::from(time) * u128::from(self.timescale);
        let time = match rounds_up {
            true => time.checked_add(scale.saturating_sub(1)),
            false => Some(time),
        };
        let time = time.and_then(|time| time.checked_div(scale));
        i64::try_from(time.unwrap_or(0)).unwrap_or(i64::MAX)
    }

    /// Where to start.
    pub(crate) fn first_position(&self) -> Position {
        self.position_in(0, i64::MIN)
    }

    /// Where to go on for a time.
    pub(crate) fn position_at(&self, time: i64) -> Position {
        let next = self.parts.partition_point(|part| part.start <= time);
        let mut index = next.saturating_sub(1);
        // Nothing is presented until the next one.
        if next < self.parts.len() && time >= self.parts[index].end {
            index = next;
        }
        self.position_in(index, time)
    }

    /// The start of a part, or where to go on for a later time in it.
    fn position_in(&self, index: usize, time: i64) -> Position {
        /// How many samples to look at for the last one that is presented. Only
        /// strange files have so many B-frames in a row.
        const MAX_REORDERED: usize = 32;

        let part = self.parts[index];
        let mut position = Position {
            part: index,
            index: 0,
            end: usize::MAX,
        };
        if part.end < i64::MAX {
            let end = part.end.saturating_sub(part.offset);
            let limit = end.saturating_sub(self.min_time_offset);
            position.end = self.samples.partition_point(|time| time < limit);
            let last = (0..position.end).rev().take(MAX_REORDERED);
            let last = last.filter_map(|index| self.samples.get(index));
            position.end -= last.take_while(|sample| sample.time >= end).count();
        }
        let is_whole = self.parts.len() == 1 && part.end == i64::MAX;
        let search_time = self.search_time(part, time);
        if time > part.start && is_whole {
            position.index = self.key_sample_at(search_time);
        } else if search_time > i64::MIN {
            position.index = self.key_sample_before(search_time);
        }
        position
    }

    /// The time in the samples to look for a key sample at, in order to start a
    /// part or go on in it. `i64::MIN` is for the first sample.
    fn search_time(&self, part: Part, time: i64) -> i64 {
        if time > part.start {
            let time = time.min(part.end.saturating_sub(1));
            return time.saturating_sub(part.offset);
        }
        if part.start == i64::MIN {
            return i64::MIN;
        }
        let is_compressed = self.descriptions.iter().all(|d| d.units.is_none());
        let preroll = match self.kind {
            TrackKind::Audio if is_compressed => i64::from(self.timescale) / PREROLL,
            _ => 0,
        };
        part.start
            .saturating_sub(part.offset)
            .saturating_sub(preroll)
    }

    /// Like `search_time`, for a track with one part.
    pub(crate) fn search_time_at(&self, time: i64) -> i64 {
        self.search_time(self.parts[0], time)
    }

    pub(crate) fn part_count(&self) -> usize {
        self.parts.len()
    }

    /// Forgets the samples, before those of a fragment somewhere else.
    pub(crate) fn clear(&mut self) {
        self.samples = Samples::default();
        self.end = 0;
        self.last_time = i64::MIN;
        self.is_placed = false;
    }

    /// Decoding time after the last sample.
    pub(crate) fn next_time(&self) -> i64 {
        self.end.saturating_add(self.shift)
    }

    /// When the first sample after those that are known is due.
    pub(crate) fn next_due(&self) -> i64 {
        self.next_time().saturating_add(self.parts[0].offset)
    }

    /// Sets the time after all samples, in nanoseconds, if none is known.
    pub(crate) fn set_end(&mut self, end: i64) {
        self.media_end = self.media_end.max(self.units_of_nanoseconds(end.into()));
    }

    /// Whether samples up to a presentation time are known.
    pub(crate) fn has_reached(&self, time: i64) -> bool {
        self.next_time() > time.saturating_sub(self.min_time_offset)
    }

    /// Whether there is a key sample at or before a time.
    pub(crate) fn has_key_before(&self, time: i64) -> bool {
        let mut keys = self.samples.keys_before(self.end_of_search(time));
        keys.any(|(_, sample)| sample.time <= time)
    }

    /// The same position as one in another version of this track, which has fewer
    /// samples.
    pub(crate) fn position_like(&self, other: &Track, position: &Position) -> Position {
        let sample = other.sample(position.index);
        let time = sample.map_or(other.next_time(), |sample| sample.decode_time);
        Position {
            index: self.samples.partition_point(|t| t < time),
            ..*position
        }
    }

    /// Converts a time to units of the track.
    pub(crate) fn units_of(&self, time: Duration) -> i64 {
        self.units_of_nanoseconds(i128::try_from(time.as_nanos()).unwrap_or(i128::MAX))
    }

    fn units_of_nanoseconds(&self, time: i128) -> i64 {
        let time = time * i128::from(self.timescale) / 1_000_000_000;
        i64::try_from(time).unwrap_or(i64::MAX)
    }

    /// Like [`Track::key_sample_at`], but does not go through all samples, and
    /// returns 0 if there is none.
    fn key_sample_before(&self, time: i64) -> usize {
        let mut keys = self.samples.keys_before(self.end_of_search(time));
        keys.find(|(_, sample)| sample.time <= time)
            .map_or(0, |(index, _)| index)
    }

    /// Index after the last sample that can have a presentation time up to
    /// `time`. The samples have to be sorted.
    fn end_of_search(&self, time: i64) -> usize {
        let limit = time.saturating_sub(self.min_time_offset);
        self.samples.partition_point(|time| time <= limit)
    }

    /// The sample at a position. This goes on to the next part if necessary.
    pub(crate) fn presented(&self, position: &mut Position) -> Option<Presented> {
        while position.index >= position.end.min(self.samples.len()) {
            if position.part + 1 >= self.parts.len() {
                return None;
            }
            *position = self.position_in(position.part + 1, i64::MIN);
        }
        let part = self.parts[position.part];
        let mut sample = self.samples.get(position.index)?;
        sample.time = sample.time.saturating_add(part.offset);
        sample.decode_time = sample.decode_time.saturating_add(part.offset);
        Some(Presented {
            index: position.index,
            sample,
            shown: part.shown(&sample),
            due: match position.part {
                0 => sample.decode_time,
                _ => sample.decode_time.max(part.start),
            },
        })
    }

    /// The units that a run of samples is made of, if it is uncompressed audio.
    pub(crate) fn units(&self, description: u32) -> Option<Units> {
        self.descriptions.get(description as usize)?.units
    }

    /// Adds samples after the last one. Returns `false` if there is no room for
    /// more.
    pub(crate) fn add(&mut self, mut run: Run, budget: &mut Budget) -> bool {
        let units = self.units(run.description);
        while run.count > 0 {
            // Uncompressed audio goes in blocks.
            let limit = match units {
                Some(units) if run.size > 0 => (BLOCK_FRAMES / units.frames.max(1)).max(1),
                _ => 1,
            };
            // This may make too large blocks. Only the size matters then.
            let limit = limit.min((u32::MAX / 2) / run.size.max(1)).max(1);
            let mut count = run.count.min(limit);
            let decode_time = self.end.saturating_add(self.shift);
            if limit > 1 {
                let samples = &mut self.samples;
                let size = samples.size_before(run.offset, decode_time, run.description);
                let room = size.map_or(0, |size| limit.saturating_sub(size / run.size));
                if room > 0 {
                    count = count.min(room);
                    samples.extend_last(count * run.size, run.duration.saturating_mul(count));
                    self.media_end = self.media_end.max(samples.end_time());
                    self.advance(&mut run, count);
                    continue;
                }
            }
            if budget.0 == 0 {
                return false;
            }
            budget.0 -= 1;
            let sample = Sample {
                offset: run.offset,
                size: count * run.size,
                time: decode_time.saturating_add(run.time_offset.into()),
                decode_time,
                duration: run.duration.saturating_mul(count),
                is_key: run.is_key,
                description: run.description,
            };
            let time_offset = sample.time.saturating_sub(decode_time);
            self.min_time_offset = self.min_time_offset.min(time_offset);
            self.max_time_offset = self.max_time_offset.max(time_offset);
            self.is_sorted &= self.last_time <= decode_time;
            self.last_time = decode_time;
            self.samples.push(sample, run.time_offset);
            self.media_end = self.media_end.max(self.samples.end_time());
            self.advance(&mut run, count);
        }
        true
    }

    /// Goes past the first samples of a run.
    fn advance(&mut self, run: &mut Run, count: u32) {
        let (size, duration) = (u64::from(run.size), i64::from(run.duration));
        run.offset = run.offset.saturating_add(size * u64::from(count));
        run.count -= count;
        self.end = self.end.saturating_add(duration * i64::from(count));
    }

    /// The number that identifies the track in the file.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// What the track contains.
    pub fn kind(&self) -> TrackKind {
        self.kind
    }

    /// Whether the track is meant to be used unless someone chooses another.
    pub fn is_enabled(&self) -> bool {
        self.is_enabled
    }

    /// Its name, for example to tell a commentary from the usual sound. Most
    /// tracks have none.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Whether it only has the names or pictures of chapters, and is not to be
    /// shown along with the others. [`Reader::chapters`](crate::Reader::chapters)
    /// reads the names.
    pub fn is_chapters(&self) -> bool {
        self.is_chapters
    }

    /// The language as three letters (ISO 639-2), for example `eng`.
    pub fn language(&self) -> Option<&str> {
        self.language
            .as_ref()
            .and_then(|l| std::str::from_utf8(l).ok())
    }

    /// Degrees by which to turn the pictures clockwise before showing them: 0,
    /// 90, 180 or 270. Phones make such files. For anything else, see
    /// [`Track::matrix`].
    pub fn rotation(&self) -> u32 {
        let [a, b, _, c, d, ..] = self.matrix.map(i32::signum);
        match [a, b, c, d] {
            [0, 1, -1, 0] => 90,
            [-1, 0, 0, -1] => 180,
            [0, -1, 1, 0] => 270,
            _ => 0,
        }
    }

    /// How to transform the pictures, as nine numbers a, b, u, c, d, v, x, y, w.
    /// A point (p, q) goes to (a p + c q + x, b p + d q + y). The numbers u, v
    /// and w have 30 bits after the point, the others 16.
    pub fn matrix(&self) -> [i32; 9] {
        self.matrix
    }

    /// Units per second for the times of samples.
    pub fn timescale(&self) -> u32 {
        self.timescale
    }

    /// Units per second for the durations of [edits](Track::edits).
    pub fn movie_timescale(&self) -> u32 {
        self.movie_timescale
    }

    /// Which parts of the track to present. Mostly there are none, or one that
    /// leaves out something at the start.
    ///
    /// [`Reader::next_packet`](crate::Reader::next_packet) follows all of them.
    /// The times of [samples](Track::samples) only take into account where the
    /// first one puts them.
    ///
    /// Speeds other than the normal one have no effect.
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// When the track ends, in units of the track.
    pub fn duration(&self) -> u64 {
        if self.is_open || self.movie_timescale == 0 {
            let offset = self.parts.last().map_or(0, |part| part.offset);
            return u64::try_from(self.media_end.saturating_add(offset)).unwrap_or(0);
        }
        let edits = self.edits.iter();
        let edits = edits.fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let duration = u128::from(edits) * u128::from(self.timescale);
        u64::try_from(duration / u128::from(self.movie_timescale)).unwrap_or(u64::MAX)
    }

    /// Converts a time of this track to nanoseconds.
    pub fn nanoseconds(&self, time: i64) -> i64 {
        let time = i128::from(time) * 1_000_000_000;
        let time = time.div_euclid(self.timescale.into());
        time.clamp(i64::MIN.into(), i64::MAX.into()) as i64
    }

    /// How the samples are coded.
    pub fn descriptions(&self) -> &[SampleDescription] {
        &self.descriptions
    }

    /// The number of samples.
    ///
    /// Uncompressed audio is put together in blocks of about 1024 points in
    /// time, and each of them counts as one sample.
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    /// A sample by its index, in decoding order.
    pub fn sample(&self, index: usize) -> Option<Sample> {
        self.samples.get(index)
    }

    /// All samples in decoding order, as they are in the file. This has each of
    /// them once, also if [edits](Track::edits) repeat or leave out some.
    pub fn samples(&self) -> impl ExactSizeIterator<Item = Sample> + DoubleEndedIterator {
        self.samples.iter()
    }

    /// Index of the sample to start decoding with in order to present what
    /// belongs to a time: the last key sample at or before it. If there is
    /// none, it is the first key sample, or else the first sample.
    pub fn key_sample_at(&self, time: i64) -> usize {
        let end = match self.is_sorted {
            true => self.end_of_search(time),
            false => self.samples.len(),
        };
        // Decoding order is not always the order of times.
        let mut latest: Option<(usize, i64)> = None;
        for (index, sample) in self.samples.keys_before(end) {
            // Whether everything before is earlier too.
            let last_time = sample.decode_time.saturating_add(self.max_time_offset);
            if self.is_sorted && latest.is_some_and(|(_, time)| time >= last_time) {
                break;
            }
            if sample.time <= time && latest.is_none_or(|(_, time)| time < sample.time) {
                latest = Some((index, sample.time));
            }
        }
        let latest = latest.map(|(index, _)| index);
        latest.or_else(|| self.samples.first_key()).unwrap_or(0)
    }
}

/// Whether a box in `minf` is the one that depends on the kind of track.
fn is_media_header(kind: &[u8; 4]) -> bool {
    matches!(kind, b"vmhd" | b"smhd" | b"gmhd" | b"nmhd" | b"sthd")
}

/// Reads an `elst` box.
fn edits(mut elst: Fields) -> Result<Vec<Edit>> {
    let (version, _) = elst.version()?;
    let count = elst.u32()?;
    let mut edits = Vec::new();
    for _ in 0..count {
        let duration = elst.time(version)?;
        let start = match version {
            1 => elst.u64()? as i64,
            _ => elst.i32()?.into(),
        };
        edits.push(Edit {
            duration,
            start: u64::try_from(start).ok(),
            rate: elst.i32()?,
        });
    }
    Ok(edits)
}

/// How far edits move the track, in its units.
fn shift(edits: &[Edit], timescale: u32, movie_timescale: u32) -> i64 {
    let mut delay = 0u64;
    for edit in edits {
        if let Some(start) = edit.start {
            let delay = u128::from(delay) * u128::from(timescale);
            let delay = delay.checked_div(movie_timescale.into()).unwrap_or(0);
            let delay = i64::try_from(delay).unwrap_or(0);
            return delay.saturating_sub(start as i64);
        }
        delay = delay.saturating_add(edit.duration);
    }
    0
}

/// Which entries of a `dref` box are for data in other files.
fn external_references(mut dref: Fields) -> Result<Vec<bool>> {
    const IS_IN_THIS_FILE: u32 = 1;
    dref.version()?;
    dref.u32()?;
    let is_external = |(_, mut reference): (_, Fields)| {
        let flags = reference.version().map_or(IS_IN_THIS_FILE, |v| v.1);
        // Without a place there is no other file.
        flags & IS_IN_THIS_FILE == 0 && reference.0.iter().any(|&byte| byte != 0)
    };
    Ok(boxes(dref.0).map(is_external).collect())
}

/// The language in an `mdhd` box: three letters with 5 bits each, or in old MOV
/// files a number from the Macintosh.
fn language(code: u16) -> Option<[u8; 3]> {
    const MACINTOSH: [&[u8; 3]; 15] = [
        b"eng", b"fre", b"ger", b"ita", b"dut", b"swe", b"spa", b"dan", b"por", b"nor", b"heb",
        b"jpn", b"ara", b"fin", b"gre",
    ];
    if code < 0x400 {
        return MACINTOSH.get(usize::from(code)).map(|language| **language);
    }
    let letters = [code >> 10, code >> 5, code].map(|bits| (bits & 0x1f) as u8 + 0x60);
    let is_language = letters.iter().all(u8::is_ascii_lowercase) && letters != *b"und";
    is_language.then_some(letters)
}
