//! Writing `ftyp` and `moov`.

use std::time::Duration;

use crate::boxes::{put_box, put_u32s};
use crate::chapters::put_chpl;
use crate::metadata::put_metadata;
use crate::writer::TrackWriter;
use crate::{Chapter, Codec, Edit, Error, Format, Metadata, Result, TrackKind};

const NORMAL_RATE: i32 = 0x1_0000;

pub(crate) fn put_file_type(out: &mut Vec<u8>, format: Format) {
    put_box(out, b"ftyp", |out| {
        let brands: &[u8] = match format {
            Format::Mp4 => b"isom\0\0\x02\0isomiso2mp41",
            Format::Mov => b"qt  \0\0\x02\0qt  ",
        };
        out.extend(brands);
    });
}

/// A track with its times, as they go into the file.
struct Timing {
    /// Added to the time from decoding to presentation, so that it is never
    /// negative.
    delay: i64,
    /// All samples, in units of the track.
    media_duration: u64,
    edits: Vec<Edit>,
    /// In units of the movie.
    duration: u64,
}

impl Timing {
    fn new(track: &TrackWriter, movie_timescale: u32) -> Timing {
        let timescale = track.settings.timescale;
        let offsets = track.time_offsets.iter().map(|&(_, offset)| offset);
        let delay = i64::from(offsets.min().unwrap_or(0).min(0)).abs();
        let durations = track.durations.iter();
        let media_duration = durations
            .map(|&(count, duration)| u64::from(count) * u64::from(duration))
            .sum();
        // Where time 0 is in the file, in units of the track.
        let start = delay - track.first_decode_time;
        // Not negative, because no sample is presented before it is decoded.
        let end = start.saturating_add(track.end).max(0) as u64;

        // The last packet may be longer than what is used of it.
        let is_cut = track.units.is_some() && media_duration > end;

        let mut edits = Vec::new();
        if let Some(copied) = &track.edits {
            let moved = copied.shift.saturating_add(start);
            for edit in &copied.edits {
                let start = edit.start.map(|start| start.saturating_add_signed(moved));
                let duration = match (edit.duration, start) {
                    // Up to the end.
                    (0, Some(start)) => {
                        let left = end.saturating_sub(start);
                        scale(left, timescale, movie_timescale, u64::from(timescale) - 1)
                    }
                    (duration, _) => {
                        let half = u64::from(copied.movie_timescale) / 2;
                        scale(duration, copied.movie_timescale, movie_timescale, half)
                    }
                };
                edits.push(Edit {
                    duration,
                    start,
                    rate: edit.rate,
                });
            }
        } else if (start != 0 || is_cut) && track.count > 0 {
            if start < 0 {
                let half = u64::from(timescale) / 2;
                edits.push(Edit {
                    duration: scale(start.unsigned_abs(), timescale, movie_timescale, half),
                    start: None,
                    rate: NORMAL_RATE,
                });
            }
            let start = start.max(0) as u64;
            // Up, so that the end does not get lost.
            let up = u64::from(timescale) - 1;
            edits.push(Edit {
                duration: scale(end.saturating_sub(start), timescale, movie_timescale, up),
                start: Some(start),
                rate: NORMAL_RATE,
            });
        }
        let edited = edits
            .iter()
            .fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let duration = match edits.is_empty() {
            true => {
                let up = u64::from(timescale) - 1;
                scale(media_duration, timescale, movie_timescale, up)
            }
            false => edited,
        };
        Timing {
            delay,
            media_duration,
            edits,
            duration,
        }
    }
}

/// Converts a time from one timescale to another. `rounding` is added before the
/// division.
fn scale(time: u64, from: u32, to: u32, rounding: u64) -> u64 {
    let time = u128::from(time) * u128::from(to) + u128::from(rounding);
    u64::try_from(time / u128::from(from)).unwrap_or(u64::MAX)
}

/// Finds units for the whole movie, and the times of the tracks in them.
fn timing(tracks: &[TrackWriter]) -> (u32, Vec<Timing>) {
    let copied = tracks.iter().filter_map(|track| track.edits.as_ref());
    let copied = copied.map(|edits| edits.movie_timescale);
    let timescales = tracks.iter().map(|track| track.settings.timescale);
    // The best ones are exact for all tracks. But long times should fit in 32
    // bits, because not every program expects more.
    let exact = timescales.clone().chain(copied).try_fold(1, |sum, scale| {
        let multiple = u64::from(sum) / u64::from(divisor(sum, scale)) * u64::from(scale);
        u32::try_from(multiple).ok()
    });
    let with = |scale| -> Vec<Timing> {
        let tracks = tracks.iter();
        tracks.map(|track| Timing::new(track, scale)).collect()
    };
    for scale in exact.into_iter().chain(timescales.max()) {
        let timings = with(scale);
        let is_short = |timing: &Timing| timing.duration <= u32::MAX.into();
        if timings.iter().all(is_short) {
            return (scale, timings);
        }
    }
    (1000, with(1000))
}

/// The greatest common divisor.
fn divisor(a: u32, b: u32) -> u32 {
    match b {
        0 => a.max(1),
        _ => divisor(b, a % b),
    }
}

/// How long the longest track is.
pub(crate) fn duration(tracks: &[TrackWriter]) -> Duration {
    let (timescale, timings) = timing(tracks);
    let duration = timings.iter().map(|timing| timing.duration).max();
    let nanos = scale(duration.unwrap_or(0), timescale, 1_000_000_000, 0);
    Duration::from_nanos(nanos)
}

/// Adds the `moov` box.
pub(crate) fn put_movie(
    out: &mut Vec<u8>,
    format: Format,
    tracks: &[TrackWriter],
    metadata: &Metadata,
    chapters: &[Chapter],
) -> Result<()> {
    let (timescale, timings) = timing(tracks);
    let duration = timings.iter().map(|timing| timing.duration).max();
    let duration = duration.unwrap_or(0);
    let start = out.len();
    put_box(out, b"moov", |out| {
        put_box(out, b"mvhd", |out| {
            let is_long = put_version(out, 0, duration);
            put_creation(out, is_long);
            put_u32s(out, &[timescale]);
            put_time(out, is_long, duration);
            // Normal speed and volume.
            put_u32s(out, &[0x1_0000]);
            out.extend([1, 0]);
            out.extend([0; 10]);
            put_u32s(out, &[0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000]);
            out.extend([0; 24]);
            put_u32s(out, &[tracks.len() as u32 + 1]);
        });
        // Text comes first, because programs may only look at one of them.
        let of_chapters = (1..).zip(tracks).filter(|(_, track)| track.is_chapters);
        let mut chapter_ids: Vec<(u32, bool)> = of_chapters
            .map(|(id, track)| (id, track.settings.kind != TrackKind::Text))
            .collect();
        chapter_ids.sort_by_key(|&(_, is_picture)| is_picture);
        let chapter_ids: Vec<u32> = chapter_ids.iter().map(|&(id, _)| id).collect();
        for (index, (track, timing)) in tracks.iter().zip(&timings).enumerate() {
            put_track(out, format, index as u32 + 1, track, timing, &chapter_ids);
        }
        let mut more = Vec::new();
        if format == Format::Mp4 && !chapters.is_empty() {
            put_chpl(&mut more, chapters);
        }
        put_metadata(out, format, metadata, &more);
    });
    // All boxes in it are shorter.
    match u32::try_from(out.len() - start) {
        Ok(_) => Ok(()),
        Err(_) => Err(Error::Unsupported("so many samples")),
    }
}

/// Adds version and flags. The version is 1 if one of the times has more than
/// 32 bits.
fn put_version(out: &mut Vec<u8>, flags: u32, longest: u64) -> bool {
    let is_long = longest > u32::MAX.into();
    put_u32s(out, &[u32::from(is_long) << 24 | flags]);
    is_long
}

fn put_time(out: &mut Vec<u8>, is_long: bool, time: u64) {
    match is_long {
        true => out.extend(time.to_be_bytes()),
        false => put_u32s(out, &[time as u32]),
    }
}

/// When it was created and changed: unknown.
fn put_creation(out: &mut Vec<u8>, is_long: bool) {
    put_time(out, is_long, 0);
    put_time(out, is_long, 0);
}

fn put_track(
    out: &mut Vec<u8>,
    format: Format,
    id: u32,
    track: &TrackWriter,
    timing: &Timing,
    chapter_ids: &[u32],
) {
    const IS_ENABLED: u32 = 1;
    const IS_IN_MOVIE: u32 = 2;

    let settings = &track.settings;
    put_box(out, b"trak", |out| {
        put_box(out, b"tkhd", |out| {
            let flags = IS_IN_MOVIE | if settings.is_enabled { IS_ENABLED } else { 0 };
            let is_long = put_version(out, flags, timing.duration);
            put_creation(out, is_long);
            put_u32s(out, &[id, 0]);
            put_time(out, is_long, timing.duration);
            out.extend([0; 8]);
            out.extend(settings.placement);
            out.extend([0; 2]);
            put_u32s(out, &settings.matrix.map(|value| value as u32));
            put_u32s(out, &settings.size);
        });
        if !timing.edits.is_empty() {
            put_box(out, b"edts", |out| put_edits(out, &timing.edits));
        }
        if !track.is_chapters && !chapter_ids.is_empty() {
            put_box(out, b"tref", |out| {
                put_box(out, b"chap", |out| put_u32s(out, chapter_ids));
            });
        }
        put_box(out, b"mdia", |out| {
            put_box(out, b"mdhd", |out| {
                let is_long = put_version(out, 0, timing.media_duration);
                put_creation(out, is_long);
                put_u32s(out, &[settings.timescale]);
                put_time(out, is_long, timing.media_duration);
                let letters = settings.language.map(|letter| u16::from(letter & 0x1f));
                let language = letters.iter().fold(0, |sum, letter| sum << 5 | letter);
                out.extend(language.to_be_bytes());
                out.extend([0; 2]);
            });
            // Some handlers only exist in one of the formats.
            let origin = settings.origin.as_ref();
            let origin = origin.filter(|origin| origin.0 == format);
            let handler = match (origin, settings.kind) {
                (Some((_, handler, _)), _) => handler,
                (None, TrackKind::Video) => b"vide",
                (None, TrackKind::Audio) => b"soun",
                (None, _) => b"sbtl",
            };
            put_handler(out, format, b"mhlr", handler);
            put_box(out, b"minf", |out| {
                match (origin, handler) {
                    (Some((_, _, header)), _) if !header.is_empty() => out.extend(header),
                    (_, b"vide") => put_box(out, b"vmhd", |out| {
                        out.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
                    }),
                    (_, b"soun") => put_box(out, b"smhd", |out| out.extend([0; 8])),
                    _ => put_box(out, b"nmhd", |out| out.extend([0; 4])),
                }
                if format == Format::Mov {
                    put_handler(out, format, b"dhlr", b"url ");
                }
                put_box(out, b"dinf", |out| {
                    put_box(out, b"dref", |out| {
                        put_u32s(out, &[0, 1]);
                        // The flag says that the data is in this file.
                        put_box(out, b"url ", |out| put_u32s(out, &[1]));
                    });
                });
                put_box(out, b"stbl", |out| put_table(out, track, timing));
            });
        });
        if let Some(name) = &settings.name {
            put_box(out, b"udta", |out| {
                put_box(out, b"name", |out| out.extend(name.bytes()));
            });
        }
    });
}

fn put_edits(out: &mut Vec<u8>, edits: &[Edit]) {
    put_box(out, b"elst", |out| {
        let times = edits.iter().map(|edit| {
            // As starts are signed, they have one bit less.
            let start = edit.start.map_or(0, |start| start.saturating_mul(2));
            edit.duration.max(start)
        });
        let is_long = put_version(out, 0, times.max().unwrap_or(0));
        put_u32s(out, &[edits.len() as u32]);
        for edit in edits {
            put_time(out, is_long, edit.duration);
            // -1 presents nothing.
            put_time(out, is_long, edit.start.unwrap_or(u64::MAX));
            put_u32s(out, &[edit.rate as u32]);
        }
    });
}

/// Adds an `hdlr` box. The component is only for MOV.
fn put_handler(out: &mut Vec<u8>, format: Format, component: &[u8; 4], handler: &[u8; 4]) {
    put_box(out, b"hdlr", |out| {
        out.extend([0; 4]);
        out.extend(match format {
            Format::Mp4 => &[0; 4],
            Format::Mov => component,
        });
        out.extend(handler);
        // An empty name in either format.
        out.extend([0; 13]);
    });
}

/// Adds the boxes in `stbl`.
fn put_table(out: &mut Vec<u8>, track: &TrackWriter, timing: &Timing) {
    let count = track.count;
    put_box(out, b"stsd", |out| {
        let versions = track.entries.iter().map(|entry| entry.table_version);
        let version = u32::from(versions.max().unwrap_or(0));
        put_u32s(out, &[version << 24, track.entries.len() as u32]);
        for entry in &track.entries {
            put_box(out, &entry.format, |out| out.extend(&entry.contents));
        }
    });
    put_box(out, b"stts", |out| {
        put_u32s(out, &[0, track.durations.len() as u32]);
        for &(count, duration) in &track.durations {
            put_u32s(out, &[count, duration]);
        }
    });
    let mut offsets = track.time_offsets.iter();
    if offsets.any(|&(_, offset)| i64::from(offset) + timing.delay != 0) {
        put_box(out, b"ctts", |out| {
            put_u32s(out, &[0, track.time_offsets.len() as u32]);
            for &(count, offset) in &track.time_offsets {
                let offset = i64::from(offset) + timing.delay;
                put_u32s(out, &[count, offset as u32]);
            }
        });
    }
    // Without this box, all are key samples.
    if track.units.is_none() && track.keys.len() < count as usize {
        put_box(out, b"stss", |out| {
            put_u32s(out, &[0, track.keys.len() as u32]);
            put_u32s(out, &track.keys);
        });
    }
    put_preroll(out, track);
    put_box(out, b"stsc", |out| {
        // Only where something changes.
        let mut runs = Vec::new();
        let mut last = None;
        for (number, chunk) in (1..).zip(&track.chunks) {
            let run = [chunk.count, chunk.description + 1];
            if last.replace(run) != Some(run) {
                runs.push([number, run[0], run[1]]);
            }
        }
        put_u32s(out, &[0, runs.len() as u32]);
        runs.iter().for_each(|run| put_u32s(out, run));
    });
    put_box(out, b"stsz", |out| match track.units {
        // Where a sample is less than what can be decoded, MOV files give 1.
        Some(units) if units.frames > 1 => put_u32s(out, &[0, 1, count]),
        Some(units) => put_u32s(out, &[0, units.bytes, count]),
        None => {
            put_u32s(out, &[0, 0, count]);
            put_u32s(out, &track.sizes);
        }
    });
    let chunks = track.chunks.len() as u32;
    let offsets = track.chunks.iter().map(|chunk| chunk.offset);
    if offsets.clone().max().unwrap_or(0) > u32::MAX.into() {
        put_box(out, b"co64", |out| {
            put_u32s(out, &[0, chunks]);
            offsets.for_each(|offset| out.extend(offset.to_be_bytes()));
        });
    } else {
        put_box(out, b"stco", |out| {
            put_u32s(out, &[0, chunks]);
            offsets.for_each(|offset| put_u32s(out, &[offset as u32]));
        });
    }
}

/// Says how many samples to decode before the first one that sounds right.
/// Opus in MP4 has to have this.
fn put_preroll(out: &mut Vec<u8>, track: &TrackWriter) {
    let mut descriptions = track.settings.descriptions.iter();
    let is_opus = descriptions.all(|description| description.codec() == Codec::Opus);
    let Some(&(_, duration)) = track.durations.first().filter(|_| is_opus) else {
        return;
    };
    // 80 ms.
    let distance = (u64::from(track.settings.timescale) * 80).div_ceil(1000);
    let distance = distance.div_ceil(u64::from(duration.max(1)));
    let distance = -i16::try_from(distance).unwrap_or(i16::MAX);
    put_box(out, b"sgpd", |out| {
        put_u32s(out, &[1 << 24]);
        out.extend(b"roll");
        put_u32s(out, &[2, 1]);
        out.extend(distance.to_be_bytes());
    });
    put_box(out, b"sbgp", |out| {
        put_u32s(out, &[0]);
        out.extend(b"roll");
        put_u32s(out, &[1, track.count, 1]);
    });
}
