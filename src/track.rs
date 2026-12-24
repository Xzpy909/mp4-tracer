//! `trak`: a track and the samples in it.

use crate::boxes::{Fields, boxes, find, need, put_box};
use crate::description::{SampleDescription, Units};
use crate::table::{SampleTable, add_table};
use crate::{Error, FourCc, Result};

/// The most samples that a file may have, which is about three days of video
/// with 60 pictures per second. This limits the memory that a damaged file can
/// take up.
pub(crate) const MAX_SAMPLES: u64 = 1 << 24;

/// About how many points in time go into a block of uncompressed audio.
const BLOCK_FRAMES: u32 = 1024;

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
    pub(crate) appearance: Appearance,
    matrix: [i32; 9],
    language: Option<[u8; 3]>,
    timescale: u32,
    movie_timescale: u32,
    edits: Vec<Edit>,
    /// Added to the times in the file.
    pub(crate) shift: i64,
    pub(crate) descriptions: Vec<SampleDescription>,
    samples: Vec<Sample>,
    /// Decoding time after the last sample, as in the file.
    pub(crate) end: i64,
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
            samples: Vec::new(),
            end: 0,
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
            if let Some(last) = self.samples.last_mut().filter(|_| limit > 1) {
                let room = limit.saturating_sub(last.size / run.size);
                let continues = last.offset.checked_add(last.size.into()) == Some(run.offset)
                    && last.decode_time.checked_add(last.duration.into()) == Some(decode_time)
                    && last.description == run.description;
                if continues && room > 0 {
                    count = count.min(room);
                    last.size += count * run.size;
                    last.duration = last
                        .duration
                        .saturating_add(run.duration.saturating_mul(count));
                    self.advance(&mut run, count);
                    continue;
                }
            }
            if budget.0 == 0 {
                return false;
            }
            budget.0 -= 1;
            self.samples.push(Sample {
                offset: run.offset,
                size: count * run.size,
                time: decode_time.saturating_add(run.time_offset.into()),
                decode_time,
                duration: run.duration.saturating_mul(count),
                is_key: run.is_key,
                description: run.description,
            });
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
    /// The times of samples take into account where the first edit puts them.
    /// Further edits have no effect on them.
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// When the track ends, in units of the track.
    pub fn duration(&self) -> u64 {
        let edits = self.edits.iter();
        let edits = edits.fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let last_is_open = self.edits.last().is_none_or(|edit| edit.duration == 0);
        if !last_is_open && self.movie_timescale > 0 {
            let duration = u128::from(edits) * u128::from(self.timescale);
            return u64::try_from(duration / u128::from(self.movie_timescale)).unwrap_or(u64::MAX);
        }
        let end = |sample: &Sample| sample.time.saturating_add(sample.duration.into());
        let end = self.samples.iter().map(end).max().unwrap_or(0);
        u64::try_from(end).unwrap_or(0)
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
        self.samples.get(index).copied()
    }

    /// All samples in decoding order.
    pub fn samples(&self) -> impl ExactSizeIterator<Item = Sample> + DoubleEndedIterator {
        self.samples.iter().copied()
    }

    /// Index of the sample to start decoding with in order to present what
    /// belongs to a time: the last key sample at or before it. If there is
    /// none, it is the first key sample, or else the first sample.
    pub fn key_sample_at(&self, time: i64) -> usize {
        let keys = || self.samples.iter().enumerate().filter(|(_, s)| s.is_key);
        // Decoding order is not always the order of times.
        let latest = keys().filter(|(_, s)| s.time <= time);
        let latest = latest.max_by_key(|(_, s)| s.time);
        latest
            .or_else(|| keys().next())
            .map_or(0, |(index, _)| index)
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
