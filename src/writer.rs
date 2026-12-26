use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::time::Duration;

use crate::boxes::{put_box, put_u32s};
use crate::chapters::{MAX_TIME, chapter_samples, chapter_track};
use crate::description::Units;
use crate::entry::Entry;
use crate::movie::{duration, put_file_type, put_movie};
use crate::track::MAX_SAMPLES;
use crate::{
    Chapter, Edit, Error, Format, Metadata, Reader, Result, Sample, SampleDescription, Track,
    TrackKind,
};

/// Makes an MP4 or MOV file.
///
/// Add the tracks, write their samples, and call [`Writer::finish`]. Without the
/// last step the file cannot be read.
///
/// The samples of all tracks go into the file in the order in which they are
/// written. Players expect what belongs to about the same time to be close
/// together, so take turns between the tracks.
///
/// # Example
///
/// ```no_run
/// use std::fs::File;
/// use mp4_tracer::{Codec, Format, SampleDescription, SampleInfo, TrackSettings, Writer};
///
/// # fn encode() -> Option<(Vec<u8>, bool)> { None }
/// # fn main() -> mp4_tracer::Result<()> {
/// # let avcc = [];
/// let mut writer = Writer::new(File::create("clip.mp4")?, Format::Mp4)?;
/// let description = SampleDescription::for_video(Codec::H264, &avcc, 1920, 1080);
/// // 30 pictures per second.
/// let video = writer.add_track(TrackSettings::new(30, description))?;
///
/// let mut time = 0;
/// while let Some((data, is_key)) = encode() {
///     let info = SampleInfo { is_key, ..SampleInfo::new(time, 1) };
///     writer.write_sample(video, info, &data)?;
///     time += 1;
/// }
/// writer.finish()?;
/// # Ok(())
/// # }
/// ```
#[must_use = "the file is not complete without `finish`"]
pub struct Writer<W: Write + Seek> {
    out: BufWriter<W>,
    format: Format,
    /// Where the file starts in `out`.
    start: u64,
    /// Where the box with the data starts, from the start of the file.
    data_start: u64,
    /// Where the next data goes, from the start of the file.
    position: u64,
    /// After a failure it is unknown what the file has.
    is_broken: bool,
    tracks: Vec<TrackWriter>,
    /// The track of the last sample.
    last_track: Option<usize>,
    sample_count: u64,
    /// `None` if nothing was set or copied.
    metadata: Option<Metadata>,
    chapters: Option<Vec<Chapter>>,
}

/// What a new track is like.
#[derive(Debug, Clone)]
pub struct TrackSettings {
    pub(crate) kind: TrackKind,
    pub(crate) timescale: u32,
    pub(crate) language: [u8; 3],
    pub(crate) is_enabled: bool,
    pub(crate) name: Option<String>,
    pub(crate) matrix: [i32; 9],
    pub(crate) placement: [u8; 6],
    pub(crate) size: [u32; 2],
    /// Handler and media header of another file, and its format.
    pub(crate) origin: Option<(Format, [u8; 4], Vec<u8>)>,
    pub(crate) descriptions: Vec<SampleDescription>,
}

/// What to know about a sample to write it. All times are in units of the track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleInfo {
    /// When to present it. What comes before 0 is not presented, only decoded.
    pub time: i64,
    /// When to decode it. This may not go back from one sample to the next.
    ///
    /// It only differs from `time` for video with B-frames. Where a sample would
    /// be presented before it is decoded, the whole track is decoded earlier.
    ///
    /// Sound should go on without pauses, above all if it is uncompressed. It is
    /// better to fill them with silence.
    pub decode_time: i64,
    /// How long it lasts. In the file this is the time until the next one is
    /// decoded, so it only matters for the last one.
    pub duration: u32,
    /// Whether decoding can start here.
    pub is_key: bool,
    /// Index of its description in the track, mostly 0.
    pub description: u32,
}

/// The samples of a track that is being written.
pub(crate) struct TrackWriter {
    pub settings: TrackSettings,
    pub entries: Vec<Entry>,
    /// If it is uncompressed audio or similar. The file has an entry for each
    /// point in time then.
    pub units: Option<Units>,
    /// How many samples there are, in the sense of the file.
    pub count: u32,
    /// Without `units`.
    pub sizes: Vec<u32>,
    /// Pairs of a count and a duration, without the last sample.
    pub durations: Vec<(u32, u32)>,
    /// Pairs of a count and the time from decoding to presentation.
    pub time_offsets: Vec<(u32, i32)>,
    /// Numbers of key samples, from 1.
    pub keys: Vec<u32>,
    pub chunks: Vec<Chunk>,
    pub first_decode_time: i64,
    last: Option<LastSample>,
    /// When the last sample ends to be presented.
    pub end: i64,
    /// Those of a copied track.
    pub edits: Option<CopiedEdits>,
    /// Whether it has the names or pictures of chapters for the others.
    pub is_chapters: bool,
}

/// Samples that are next to each other in the file.
pub(crate) struct Chunk {
    pub offset: u64,
    pub count: u32,
    pub description: u32,
    decode_time: i64,
}

#[derive(Clone, Copy)]
struct LastSample {
    decode_time: i64,
    count: u32,
    duration: u32,
}

/// Edits of a track in another file, with the same units for its samples.
pub(crate) struct CopiedEdits {
    pub edits: Vec<Edit>,
    pub movie_timescale: u32,
    /// What was added to the times in that file.
    pub shift: i64,
}

pub(crate) const IDENTITY: [i32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];

impl SampleInfo {
    /// A key sample that is decoded when it is presented, like all in most
    /// sound tracks.
    pub fn new(time: i64, duration: u32) -> SampleInfo {
        SampleInfo {
            time,
            decode_time: time,
            duration,
            is_key: true,
            description: 0,
        }
    }
}

impl From<Sample> for SampleInfo {
    fn from(sample: Sample) -> SampleInfo {
        SampleInfo {
            time: sample.time,
            decode_time: sample.decode_time,
            duration: sample.duration,
            is_key: sample.is_key,
            description: sample.description,
        }
    }
}

impl TrackSettings {
    /// A track with video or sound. `timescale` is the number of units per second
    /// for all its times. For sound it should be the sample rate.
    pub fn new(timescale: u32, description: SampleDescription) -> TrackSettings {
        let mut size = [0; 2];
        // Sound tracks count as alternatives. Otherwise some players play all of
        // them at once.
        let mut placement = [0, 0, 0, 1, 1, 0];
        let mut kind = TrackKind::Audio;
        if let Some(video) = description.video() {
            let (width, height) = video.pixel_aspect;
            let shown = (u128::from(video.width) * u128::from(width)) << 16;
            let shown = shown.checked_div(height.into()).unwrap_or(0);
            size = [
                u32::try_from(shown).unwrap_or(u32::MAX),
                video.height.saturating_mul(0x1_0000),
            ];
            placement = [0; 6];
            kind = TrackKind::Video;
        }
        TrackSettings {
            kind,
            timescale,
            language: *b"und",
            is_enabled: true,
            name: None,
            matrix: IDENTITY,
            placement,
            size,
            origin: None,
            descriptions: vec![description],
        }
    }

    /// A track like one in another file, to write its samples to.
    ///
    /// [`Writer::copy`] does all at once, and also keeps the edits.
    pub fn like(track: &Track) -> TrackSettings {
        let appearance = &track.appearance;
        let media_header = appearance.media_header.clone();
        let first = track.descriptions().first();
        let format = first.and_then(|first| Some(first.stored.as_ref()?.format));
        let language = track.language().and_then(|l| l.as_bytes().try_into().ok());
        TrackSettings {
            kind: track.kind(),
            timescale: track.timescale(),
            language: language.unwrap_or(*b"und"),
            is_enabled: track.is_enabled(),
            name: track.name().map(String::from),
            matrix: track.matrix(),
            placement: appearance.placement,
            size: appearance.size,
            origin: format.map(|format| (format, appearance.handler, media_header)),
            descriptions: track.descriptions().to_vec(),
        }
    }

    /// Sets the language, as three letters (ISO 639-2) such as `eng`.
    pub fn with_language(mut self, language: [u8; 3]) -> TrackSettings {
        self.language = language;
        self
    }

    /// Sets the name, for example to tell a commentary from the usual sound.
    pub fn with_name(mut self, name: impl Into<String>) -> TrackSettings {
        self.name = Some(name.into());
        self
    }

    /// Turns the pictures clockwise when they are shown, by 0, 90, 180 or 270
    /// degrees. Other values count as 0.
    pub fn with_rotation(mut self, degrees: u32) -> TrackSettings {
        const ONE: i32 = 0x1_0000;
        let [width, height] = self
            .size
            .map(|size| i32::try_from(size).unwrap_or(i32::MAX));
        // This also moves them back to where they were.
        let (turn, x, y) = match degrees {
            90 => ([0, ONE, -ONE, 0], height, 0),
            180 => ([-ONE, 0, 0, -ONE], width, height),
            270 => ([0, -ONE, ONE, 0], 0, width),
            _ => ([ONE, 0, 0, ONE], 0, 0),
        };
        let [a, b, c, d] = turn;
        self.matrix = [a, b, 0, c, d, 0, x, y, IDENTITY[8]];
        self
    }

    /// Whether to use the track unless someone chooses another. Turn this off
    /// for further sound tracks in other languages, for example.
    pub fn with_enabled(mut self, is_enabled: bool) -> TrackSettings {
        self.is_enabled = is_enabled;
        self
    }

    /// Adds another description, for samples that are coded in another way.
    pub fn with_description(mut self, description: SampleDescription) -> TrackSettings {
        self.descriptions.push(description);
        self
    }
}

impl<W: Write + Seek> Writer<W> {
    /// Starts a file at the current position. It is not necessary to buffer the
    /// writes.
    pub fn new(out: W, format: Format) -> Result<Writer<W>> {
        let mut out = BufWriter::new(out);
        let start = out.stream_position()?;
        let mut header = Vec::new();
        put_file_type(&mut header, format);
        let data_start = header.len() as u64;
        // An empty box leaves room for a longer size of the data.
        let room = match format {
            Format::Mp4 => b"free",
            Format::Mov => b"wide",
        };
        put_box(&mut header, room, |_| {});
        // Up to the end of the file for now.
        put_u32s(&mut header, &[0]);
        header.extend(b"mdat");
        out.write_all(&header)?;
        Ok(Writer {
            out,
            format,
            start,
            data_start,
            position: header.len() as u64,
            is_broken: false,
            tracks: Vec::new(),
            last_track: None,
            sample_count: 0,
            metadata: None,
            chapters: None,
        })
    }

    /// Adds a track and returns its index. This is possible at any time.
    ///
    /// Fails if the format cannot have such a track. MP4 has no place for ProRes,
    /// µ-law, A-law and some kinds of uncompressed audio, and MOV none for Opus,
    /// Vorbis, FLAC and DTS. Copying from a file of the same format works with
    /// all codecs.
    pub fn add_track(&mut self, settings: TrackSettings) -> Result<usize> {
        if settings.timescale == 0 {
            return Err(Error::InvalidInput("the timescale of a track is 0"));
        }
        if !settings.language.iter().all(u8::is_ascii_lowercase) {
            return Err(Error::InvalidInput("a language needs three small letters"));
        }
        if settings.origin.as_ref().is_some_and(|o| &o.1 == b"hint") {
            return Err(Error::Unsupported("copying hint tracks"));
        }
        let descriptions = settings.descriptions.iter();
        let entries =
            descriptions.map(|description| description.entry(self.format, settings.timescale));
        let entries: Vec<Entry> = entries.collect::<Result<_>>()?;
        if entries.is_empty() {
            return Err(Error::Unsupported("a track without a description"));
        }
        let mut units = entries.iter().map(|entry| entry.units);
        let first = units.next().flatten();
        if units.any(|units| units != first) {
            return Err(Error::Unsupported("different audio in one track"));
        }
        self.tracks.push(TrackWriter::new(settings, entries, first));
        Ok(self.tracks.len() - 1)
    }

    /// Sets the title, cover and other tags. This replaces what was copied, and
    /// [`Writer::copy`] does not replace it.
    ///
    /// MOV files get the text of the usual tags in the old way too, for programs
    /// that do not know the new one.
    pub fn set_metadata(&mut self, metadata: Metadata) {
        self.metadata = Some(metadata);
    }

    /// Sets the chapters. This replaces what was copied, and [`Writer::copy`]
    /// does not replace it.
    ///
    /// They become a text track, which has no gaps: each goes on until the next
    /// one starts. Those that start after the end of the file are left out. MP4
    /// files also get the first 255 in the way of Nero.
    pub fn set_chapters(&mut self, mut chapters: Vec<Chapter>) -> Result<()> {
        if chapters.iter().any(|chapter| chapter.start > MAX_TIME) {
            return Err(Error::InvalidInput("a chapter starts too late"));
        }
        chapters.sort_by_key(|chapter| chapter.start);
        self.chapters = Some(chapters);
        Ok(())
    }

    /// Writes the next sample of a track, in decoding order. `info` can also be
    /// the [`Sample`] of another file.
    ///
    /// The data is what [`Packet::data`](crate::Packet::data) would be. For H.264
    /// and HEVC these are NAL units, each after its length and without start
    /// codes. Uncompressed audio can come in blocks of any length.
    ///
    /// If this fails, the sample is not in the file. It is possible to go on with
    /// others, unless the error is [`Error::Io`].
    pub fn write_sample(
        &mut self,
        track: usize,
        info: impl Into<SampleInfo>,
        data: &[u8],
    ) -> Result<()> {
        let info = info.into();
        self.check()?;
        let continues = self.last_track == Some(track);
        let sample_count = self.sample_count + 1;
        if sample_count > MAX_SAMPLES {
            return Err(Error::Unsupported("over 16 million samples"));
        }
        let writer = self.tracks.get_mut(track);
        let writer = writer.ok_or(Error::InvalidInput("there is no such track"))?;
        writer.add(info, data.len(), self.position, continues)?;
        self.last_track = Some(track);
        self.sample_count = sample_count;
        // The tables have it now.
        self.is_broken = true;
        self.out.write_all(data)?;
        self.is_broken = false;
        self.position += data.len() as u64;
        Ok(())
    }

    /// Copies whole tracks from another file, without coding them again. Takes
    /// their indices in [`Reader::tracks`], and returns those of the new tracks.
    ///
    /// Size, rotation, language, name and edits stay the same. This also copies
    /// the metadata and the chapters of the file, unless there are some already,
    /// from [`Writer::set_metadata`], [`Writer::set_chapters`] or an earlier copy.
    ///
    /// Tracks with the names of chapters are written anew at the end, with the
    /// first of those in `tracks` or else what [`Reader::chapters`] returns. They
    /// are `None` in the result.
    ///
    /// This does not change what [`Reader::next_packet`] returns next.
    pub fn copy<R: Read + Seek>(
        &mut self,
        reader: &mut Reader<R>,
        tracks: &[usize],
    ) -> Result<Vec<Option<usize>>> {
        reader.read_all_fragments()?;
        let all = tracks.iter().map(|&index| reader.tracks().get(index));
        let all: Option<Vec<&Track>> = all.collect();
        let all = all.ok_or(Error::InvalidInput("there is no such track"))?;
        let is_name = |track: &Track| track.is_chapters() && track.kind() == TrackKind::Text;
        let are_names: Vec<bool> = all.iter().map(|track| is_name(track)).collect();
        let settings = all.iter().filter(|track| !is_name(track));
        let settings: Vec<_> = settings.map(|track| TrackSettings::like(track)).collect();
        let with_names = tracks.iter().zip(&are_names);
        let names = with_names.clone().find(|(_, is_name)| **is_name);
        let names = names.map(|(&index, _)| index);
        let others = with_names.filter(|(_, is_name)| !**is_name);
        let others: Vec<usize> = others.map(|(&index, _)| index).collect();

        let chapters = match (&self.chapters, names) {
            (Some(_), _) => None,
            (None, Some(track)) => Some(reader.chapters_of_track(track)?),
            (None, None) => Some(reader.chapters()?),
        };
        // None is added if one of them is not possible.
        let count = self.tracks.len();
        for settings in settings {
            if let Err(error) = self.add_track(settings) {
                self.tracks.truncate(count);
                return Err(error);
            }
        }
        self.copy_samples(reader, &others, count)?;
        for (writer, &index) in self.tracks[count..].iter_mut().zip(&others) {
            let track = &reader.tracks()[index];
            writer.is_chapters = track.is_chapters();
            if !track.edits().is_empty() && track.movie_timescale() > 0 {
                let mut edits = track.edits().to_vec();
                let last = edits.last_mut();
                if let Some(last) = last.filter(|edit| track.is_open && edit.start.is_some()) {
                    // Fragments may come after what it was made for.
                    last.duration = 0;
                }
                writer.edits = Some(CopiedEdits {
                    edits,
                    movie_timescale: track.movie_timescale(),
                    shift: track.shift,
                });
            }
        }
        if let Some(mut chapters) = chapters.filter(|chapters| !chapters.is_empty()) {
            // Damaged files can have any time.
            chapters.retain(|chapter| chapter.start <= MAX_TIME);
            self.set_chapters(chapters)?;
        }
        if self.metadata.is_none() && !reader.metadata().tags().is_empty() {
            self.metadata = Some(reader.metadata().clone());
        }
        let mut new = count..self.tracks.len();
        let indices = are_names.iter();
        Ok(indices
            .map(|is_name| if *is_name { None } else { new.next() })
            .collect())
    }

    /// Copies samples to the new tracks, of which `first` is the first.
    fn copy_samples<R: Read + Seek>(
        &mut self,
        reader: &mut Reader<R>,
        tracks: &[usize],
        first: usize,
    ) -> Result<()> {
        // Not what the edits make of them, because the copy has the edits too.
        let mut positions = vec![0; tracks.len()];
        let mut data = Vec::new();
        loop {
            let next = tracks.iter().zip(&positions).enumerate();
            let next = next.filter_map(|(index, (&track, &position))| {
                let track = &reader.tracks()[track];
                let sample = track.sample(position)?;
                Some((track.nanoseconds(sample.decode_time), index, sample))
            });
            let Some((_, index, sample)) = next.min_by_key(|&(time, index, _)| (time, index))
            else {
                return Ok(());
            };
            reader.read_sample_to(tracks[index], positions[index], &mut data)?;
            positions[index] += 1;
            let mut info = SampleInfo::from(sample);
            // Damaged files may go back, which is of no use to a decoder.
            if let Some(last) = &self.tracks[first + index].last {
                info.decode_time = info.decode_time.max(last.decode_time);
            }
            self.write_sample(first + index, info, &data)?;
        }
    }

    /// Completes the file and returns what it was written to.
    pub fn finish(mut self) -> Result<W> {
        self.check()?;
        if self.tracks.is_empty() {
            return Err(Error::InvalidInput("there are no tracks"));
        }
        for track in &mut self.tracks {
            track.complete();
        }
        let mut chapters = self.chapters.take().unwrap_or_default();
        let end = duration(&self.tracks);
        chapters.retain(|chapter| chapter.start < end);
        self.write_chapters(&chapters, end)?;
        let mut header = Vec::new();
        // The box before the data stays empty, or becomes a part of its header.
        let size = self.position - self.data_start;
        let header_start = match u32::try_from(size - 8) {
            Ok(size) => {
                put_u32s(&mut header, &[size]);
                self.data_start + 8
            }
            Err(_) => {
                put_u32s(&mut header, &[1]);
                header.extend(b"mdat");
                header.extend(size.to_be_bytes());
                self.data_start
            }
        };
        let mut movie = Vec::new();
        let metadata = self.metadata.take().unwrap_or_default();
        let (format, tracks) = (self.format, &self.tracks);
        put_movie(&mut movie, format, tracks, &metadata, &chapters)?;
        self.out.write_all(&movie)?;
        self.out.seek(SeekFrom::Start(self.start + header_start))?;
        self.out.write_all(&header)?;
        let end = self.start + self.position + movie.len() as u64;
        self.out.seek(SeekFrom::Start(end))?;
        self.out.flush()?;
        let out = self.out.into_inner();
        out.map_err(|error| Error::Io(error.into_error()))
    }

    /// Adds a text track with the chapters, which start before `end`.
    fn write_chapters(&mut self, chapters: &[Chapter], end: Duration) -> Result<()> {
        if chapters.is_empty() {
            return Ok(());
        }
        let (settings, entry) = chapter_track(self.format);
        let track = self.tracks.len();
        self.tracks
            .push(TrackWriter::new(settings, vec![entry], None));
        self.tracks[track].is_chapters = true;
        for (info, data) in chapter_samples(chapters, end) {
            self.write_sample(track, info, &data)?;
        }
        self.tracks[track].complete();
        Ok(())
    }

    fn check(&self) -> Result<()> {
        match self.is_broken {
            true => Err(Error::Io(io::Error::other("writing failed before"))),
            false => Ok(()),
        }
    }
}

impl TrackWriter {
    fn new(settings: TrackSettings, entries: Vec<Entry>, units: Option<Units>) -> TrackWriter {
        TrackWriter {
            settings,
            entries,
            units,
            count: 0,
            sizes: Vec::new(),
            durations: Vec::new(),
            time_offsets: Vec::new(),
            keys: Vec::new(),
            chunks: Vec::new(),
            first_decode_time: 0,
            last: None,
            end: 0,
            edits: None,
            is_chapters: false,
        }
    }

    /// Adds a sample to the tables. `continues` tells whether the data before
    /// it is of this track too. On failure nothing changes.
    fn add(&mut self, info: SampleInfo, size: usize, offset: u64, continues: bool) -> Result<()> {
        /// Leaves room for moving them all.
        const MAX_TIME_OFFSET: i64 = i32::MAX as i64 / 2;

        if info.description as usize >= self.entries.len() {
            return Err(Error::InvalidInput("there is no such description"));
        }
        let size = u32::try_from(size).map_err(|_| Error::Unsupported("a sample over 4 GiB"))?;
        let count = match self.units {
            None => 1,
            Some(units) if size == 0 || size % units.bytes != 0 => {
                return Err(Error::InvalidInput("the audio has an incomplete part"));
            }
            Some(units) => (size / units.bytes).saturating_mul(units.frames.max(1)),
        };
        let total = self.count.checked_add(count);
        let total = total.ok_or(Error::Unsupported("so much uncompressed audio"))?;
        let time_offset = info.time.checked_sub(info.decode_time);
        let time_offset = time_offset
            .filter(|offset| offset.abs() <= MAX_TIME_OFFSET)
            .ok_or(Error::Unsupported("decoding so long before or after"))?;
        if self.units.is_some() && time_offset != 0 {
            return Err(Error::InvalidInput("audio without its time to decode"));
        }
        // Keeps all sums far from overflowing.
        if info.decode_time.unsigned_abs() > 1 << 60 {
            return Err(Error::Unsupported("so late a time"));
        }
        if let Some(last) = self.last {
            let duration = info.decode_time - last.decode_time;
            if duration < 0 {
                return Err(Error::InvalidInput("the time to decode goes back"));
            }
            let duration = u32::try_from(duration);
            let duration = duration.map_err(|_| Error::Unsupported("so long a pause"))?;
            // Programs that read such files count on it.
            let is_regular = duration % last.count == 0
                && self
                    .durations
                    .last()
                    .is_none_or(|run| run.1 == duration / last.count);
            if self.units.is_some_and(|units| units.frames > 1) && !is_regular {
                return Err(Error::Unsupported("a pause in this kind of sound"));
            }
            self.add_duration(last.count, duration);
        } else {
            self.first_decode_time = info.decode_time;
        }
        self.last = Some(LastSample {
            decode_time: info.decode_time,
            count,
            duration: info.duration,
        });
        let end = info.time + i64::from(info.duration);
        self.end = match self.count {
            0 => end,
            _ => self.end.max(end),
        };

        if info.is_key {
            self.keys.push(self.count + 1);
        }
        if self.units.is_none() {
            self.sizes.push(size);
        }
        add_run(&mut self.time_offsets, count, time_offset as i32);
        // About a second, so that a player does not have to go far.
        let timescale = i64::from(self.settings.timescale);
        match self.chunks.last_mut() {
            Some(chunk)
                if continues
                    && chunk.description == info.description
                    && info.decode_time - chunk.decode_time < timescale =>
            {
                chunk.count += count;
            }
            _ => self.chunks.push(Chunk {
                offset,
                count,
                description: info.description,
                decode_time: info.decode_time,
            }),
        }
        self.count = total;
        Ok(())
    }

    /// Adds the duration of samples that follow each other.
    fn add_duration(&mut self, count: u32, duration: u32) {
        let (each, longer) = (duration / count, duration % count);
        add_run(&mut self.durations, longer, each.saturating_add(1));
        add_run(&mut self.durations, count - longer, each);
    }

    /// Adds the duration of the last sample.
    fn complete(&mut self) {
        if let Some(last) = self.last.take() {
            // A packet of compressed audio may only be used in part. Players expect
            // all points in time to last equally long, so an edit cuts off the
            // rest.
            let usual = self.durations.last().map_or(0, |last| last.1);
            let duration = match self.units.is_some() && last.duration < last.count {
                true => usual.saturating_mul(last.count).max(last.duration),
                false => last.duration,
            };
            self.add_duration(last.count, duration);
        }
    }
}

/// Adds equal values to a list of runs.
fn add_run<T: PartialEq>(runs: &mut Vec<(u32, T)>, count: u32, value: T) {
    match runs.last_mut() {
        _ if count == 0 => {}
        Some(last) if last.1 == value => last.0 += count,
        _ => runs.push((count, value)),
    }
}
