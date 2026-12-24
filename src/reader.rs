use std::io::{Read, Seek};
use std::time::Duration;

use crate::boxes::{Fields, find};
use crate::fragment::{Defaults, add_fragment};
use crate::source::Source;
use crate::track::Budget;
use crate::{Error, Format, Result, Sample, Track};

/// An open MP4 or MOV file.
///
/// Any sample can be read at any time with [`Reader::read_sample`]. To go
/// through several tracks at once, use [`Reader::next_packet`].
pub struct Reader<R> {
    source: Source<R>,
    format: Format,
    tracks: Vec<Track>,
    /// For each track, the index of its next sample for `next_packet`, or
    /// `None` if it is not selected.
    pub(crate) positions: Vec<Option<usize>>,
}

/// A sample together with its data.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Packet {
    /// Index of its track in [`Reader::tracks`].
    pub track: usize,
    /// When to present it, and more.
    pub sample: Sample,
    /// What to give to the decoder, just as it is in the file. For H.264 and
    /// HEVC these are NAL units, each after its length.
    pub data: Vec<u8>,
}

/// Whether a file that starts like this is likely an MP4 or MOV file. This needs
/// the first 8 bytes.
pub fn is_mp4(start: &[u8]) -> bool {
    const TYPES: [&[u8]; 12] = [
        b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"PICT", b"styp", b"sidx",
        b"moof", b"uuid",
    ];
    start.get(4..8).is_some_and(|kind| TYPES.contains(&kind))
}

impl<R: Read + Seek> Reader<R> {
    /// Reads the header of a file, and those of its fragments. It is not
    /// necessary to buffer the reads.
    ///
    /// Damage does not make this fail if there is at least one track left.
    /// Damaged tracks may be missing or shorter.
    pub fn open(reader: R) -> Result<Reader<R>> {
        let mut source = Source::new(reader)?;
        let mut budget = Budget::new(source.length());
        let mut tracks = None;
        let mut defaults = Vec::new();
        let mut data = Vec::new();
        // Only old MOV files do not tell.
        let mut format = Format::Mov;
        let mut position = 0;
        while let Some((kind, start, end)) = top_level_box(&mut source, position)? {
            if position == 0 && !is_mp4(&[&[0; 4], &kind[..]].concat()) {
                return Err(Error::UnknownFormat);
            }
            match (&kind, &mut tracks) {
                (b"ftyp", None) if end - start >= 4 => {
                    let mut brand = [0; 4];
                    source.read_at(start, &mut brand)?;
                    if &brand != b"qt  " {
                        format = Format::Mp4;
                    }
                }
                (b"moov", None) => {
                    source.read_to(start, end - start, &mut data)?;
                    let moov = Fields(&data);
                    defaults = Defaults::find(moov);
                    tracks = Some(find_tracks(moov, &mut budget)?);
                }
                // Fragments can only come after the header.
                (b"moof", Some(tracks)) => {
                    source.read_to(start, end - start, &mut data)?;
                    // A damaged fragment does not make the others useless.
                    let moof = Fields(&data);
                    let _ = add_fragment(tracks, moof, position, &defaults, &mut budget);
                }
                _ => {}
            }
            position = end;
        }
        let mut tracks = match tracks {
            Some(tracks) => tracks,
            None if position == 0 => return Err(Error::UnknownFormat),
            None => return Err(Error::NoMovie),
        };
        for description in tracks.iter_mut().flat_map(|track| &mut track.descriptions) {
            description.set_format_of_file(format);
        }
        Ok(Reader {
            source,
            format,
            positions: vec![Some(0); tracks.len()],
            tracks,
        })
    }

    /// Whether it is an MP4 or a MOV file. Similar files such as M4A and 3GP count
    /// as MP4.
    pub fn format(&self) -> Format {
        self.format
    }

    /// All tracks. Other methods take an index in this list.
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// How long the longest track is.
    pub fn duration(&self) -> Duration {
        let duration = |track: &Track| {
            let (time, scale) = (track.duration(), u64::from(track.timescale()));
            let nanos = time % scale * 1_000_000_000 / scale;
            Duration::new(time / scale, nanos as u32)
        };
        self.tracks.iter().map(duration).max().unwrap_or_default()
    }

    /// Reads the data of a sample.
    pub fn read_sample(&mut self, track: usize, index: usize) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.read_sample_to(track, index, &mut data)?;
        Ok(data)
    }

    /// Like [`Reader::read_sample`], but replaces the contents of `data` instead
    /// of taking up new memory. On failure it is empty.
    pub fn read_sample_to(&mut self, track: usize, index: usize, data: &mut Vec<u8>) -> Result<()> {
        data.clear();
        let track = self.tracks.get(track);
        let track = track.ok_or(Error::Invalid("there is no such track"))?;
        let sample = track.sample(index);
        let sample = sample.ok_or(Error::Invalid("there is no such sample"))?;
        let description = track.descriptions().get(sample.description as usize);
        if description.is_some_and(|description| description.is_external) {
            return Err(Error::Unsupported("the data is in another file"));
        }
        self.source.read_to(sample.offset, sample.size.into(), data)
    }

    /// Chooses the tracks for [`Reader::next_packet`], and starts again from
    /// their beginning. Without this, it goes through all of them.
    pub fn select(&mut self, tracks: &[usize]) {
        for (index, position) in self.positions.iter_mut().enumerate() {
            *position = tracks.contains(&index).then_some(0);
        }
    }

    /// Reads the next sample of the selected tracks, or `None` at the end. Each
    /// track is in decoding order, and all advance together.
    ///
    /// After an error it is worth trying again, unless it is [`Error::Io`]: the
    /// damaged sample is skipped.
    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        let next = self.tracks.iter().zip(&self.positions).enumerate();
        let next = next.filter_map(|(index, (track, &position))| {
            let sample = track.sample(position?)?;
            Some((track.nanoseconds(sample.decode_time), index, sample))
        });
        let Some((_, track, sample)) = next.min_by_key(|&(time, index, _)| (time, index)) else {
            return Ok(None);
        };
        let index = self.positions[track].unwrap_or(0);
        self.positions[track] = Some(index + 1);
        let data = self.read_sample(track, index)?;
        Ok(Some(Packet {
            track,
            sample,
            data,
        }))
    }

    /// Makes [`Reader::next_packet`] go on at another time. Each selected track
    /// starts with the last key sample at or before that time.
    ///
    /// Reset the decoders before giving them the next packet. What they return
    /// for earlier times is not to be presented.
    pub fn seek(&mut self, time: Duration) {
        for (track, position) in self.tracks.iter().zip(&mut self.positions) {
            if let Some(position) = position {
                let time = time.as_nanos() * u128::from(track.timescale()) / 1_000_000_000;
                *position = track.key_sample_at(i64::try_from(time).unwrap_or(i64::MAX));
            }
        }
    }
}

/// Type, start of the contents and end of the box at a position in the file.
/// Returns `None` at the end, and where there is no box. One that is too long
/// ends with the file.
fn top_level_box<R: Read + Seek>(
    source: &mut Source<R>,
    position: u64,
) -> Result<Option<([u8; 4], u64, u64)>> {
    let left = source.length().saturating_sub(position);
    if left < 8 {
        return Ok(None);
    }
    let mut header = [0; 8];
    source.read_at(position, &mut header)?;
    let mut fields = Fields(&header);
    let (size, kind) = (fields.u32()?, fields.array()?);
    let (header, size) = match size {
        0 => (8, left),
        1 if left < 16 => return Ok(None),
        1 => {
            let mut size = [0; 8];
            source.read_at(position + 8, &mut size)?;
            (16, u64::from_be_bytes(size))
        }
        size => (8, size.into()),
    };
    if size < header {
        return Ok(None);
    }
    Ok(Some((kind, position + header, position + size.min(left))))
}

/// Reads the tracks in a `moov` box. Fails if there are none.
fn find_tracks(moov: Fields, budget: &mut Budget) -> Result<Vec<Track>> {
    let timescale = find(moov, &[b"mvhd"]).and_then(|mut mvhd| {
        let (version, _) = mvhd.version().ok()?;
        mvhd.time(version).ok()?;
        mvhd.time(version).ok()?;
        mvhd.u32().ok()
    });
    let mut tracks = Vec::new();
    let mut problem = Error::Invalid("there are no tracks");
    for (kind, contents) in crate::boxes::boxes(moov.0) {
        match &kind {
            b"trak" => match Track::parse(contents, timescale.unwrap_or(0), budget) {
                Ok(track) => tracks.push(track),
                Err(error) => problem = error,
            },
            b"cmov" => problem = Error::Unsupported("compressed header"),
            b"rmra" => problem = Error::Unsupported("the movie is in other files"),
            _ => {}
        }
    }
    match tracks.is_empty() {
        true => Err(problem),
        false => Ok(tracks),
    }
}
