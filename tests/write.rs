//! Writes files and reads them again.

mod common;

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::time::Duration;

use common::{CLIPS, Random, clip, copy, open};
use mp4_tracer::{
    Codec, Error, Format, FourCc, PcmFormat, Reader, Sample, SampleDescription, SampleInfo, Track,
    TrackKind, TrackSettings, Writer,
};

const FORMATS: [Format; 2] = [Format::Mp4, Format::Mov];
const S16: PcmFormat = PcmFormat {
    bits: 16,
    is_float: false,
    is_signed: true,
    is_big_endian: false,
};

type File = Cursor<Vec<u8>>;

fn writer(format: Format) -> Writer<File> {
    Writer::new(Cursor::new(Vec::new()), format).unwrap()
}

fn finish(writer: Writer<File>) -> Vec<u8> {
    writer.finish().unwrap().into_inner()
}

fn h264() -> SampleDescription {
    SampleDescription::for_video(Codec::H264, &[1, 77, 0, 30], 64, 48)
}

fn aac() -> SampleDescription {
    SampleDescription::for_audio(Codec::Aac, &[0x11, 0x90], 2, 48_000)
}

/// Writes a track with a byte for each sample, and returns it.
fn write(format: Format, settings: TrackSettings, samples: &[SampleInfo]) -> Track {
    let mut writer = writer(format);
    let track = writer.add_track(settings).unwrap();
    for (index, &sample) in samples.iter().enumerate() {
        let data = [index as u8];
        writer.write_sample(track, sample, &data).unwrap();
    }
    let data = finish(writer);
    let mut reader = open(&data).unwrap();
    assert_eq!(reader.format(), format);
    for index in 0..samples.len() {
        assert_eq!(reader.read_sample(0, index).unwrap(), [index as u8]);
    }
    reader.tracks()[0].clone()
}

fn times(track: &Track) -> Vec<(i64, i64, u32)> {
    let times = |sample: Sample| (sample.time, sample.decode_time, sample.duration);
    track.samples().map(times).collect()
}

fn info(time: i64, decode_time: i64, duration: u32, is_key: bool) -> SampleInfo {
    SampleInfo {
        decode_time,
        is_key,
        ..SampleInfo::new(time, duration)
    }
}

/// The contents of the first box of some type.
fn contents<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let at = data.windows(4).position(|window| window == kind)?;
    let size = u32::from_be_bytes(data[at - 4..at].try_into().unwrap());
    data.get(at + 4..at - 4 + size as usize)
}

#[test]
fn copies_are_the_same() {
    for name in CLIPS {
        let data = clip(name);
        for format in FORMATS {
            // The second time from a file that this has written.
            let first = copy(&data, format).unwrap();
            for copied in [copy(&first, Format::Mov).unwrap(), first] {
                let mut old = open(&data).unwrap();
                let mut new = open(&copied).unwrap();
                assert_eq!(new.duration(), old.duration(), "{name}");
                while let Some(packet) = old.next_packet().unwrap() {
                    let copy = new.next_packet().unwrap().unwrap();
                    assert_eq!(copy.track, packet.track, "{name}");
                    assert_eq!(copy.data, packet.data, "{name}");
                    let mut sample = copy.sample;
                    sample.offset = packet.sample.offset;
                    assert_eq!(sample, packet.sample, "{name}");
                }
                assert!(new.next_packet().unwrap().is_none());
                for (old, new) in old.tracks().iter().zip(new.tracks()) {
                    assert_eq!(new.kind(), old.kind());
                    assert_eq!(new.language(), old.language());
                    assert_eq!(new.timescale(), old.timescale());
                    assert_eq!(new.matrix(), old.matrix());
                    let [old, new] = [old, new].map(|track| &track.descriptions()[0]);
                    assert_eq!(new.codec(), old.codec());
                    assert_eq!(new.config(), old.config());
                    assert_eq!(new.video(), old.video());
                    assert_eq!(new.audio(), old.audio());
                }
            }
        }
    }
}

#[test]
fn copying_does_not_disturb_the_reader() {
    let data = clip("clip.mp4");
    let mut reader = open(&data).unwrap();
    reader.select(&[1]);
    reader.next_packet().unwrap();
    let mut writer = writer(Format::Mp4);
    // Only one of them, and twice.
    assert_eq!(
        writer.copy(&mut reader, &[0, 0]).unwrap(),
        [Some(0), Some(1)]
    );
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!(packet.track, 1);
    assert_eq!(packet.sample, reader.tracks()[1].sample(1).unwrap());
    let data = finish(writer);
    let copied = open(&data).unwrap();
    let [first, second] = copied.tracks() else {
        panic!("{} tracks", copied.tracks().len());
    };
    assert_eq!(first.sample_count(), reader.tracks()[0].sample_count());
    assert_eq!(times(first), times(second));
}

#[test]
fn b_frames_and_what_comes_before_the_start() {
    for format in FORMATS {
        let samples = [
            info(0, -20, 10, true),
            info(30, -10, 10, false),
            info(10, 0, 10, false),
            info(20, 10, 10, false),
            info(40, 20, 10, true),
        ];
        let track = write(format, TrackSettings::new(100, h264()), &samples);
        let expected: Vec<_> = samples
            .iter()
            .map(|sample| (sample.time, sample.decode_time, 10))
            .collect();
        assert_eq!(times(&track), expected);
        let keys: Vec<_> = track.samples().map(|sample| sample.is_key).collect();
        assert_eq!(keys, [true, false, false, false, true]);
        assert_eq!(track.duration(), 50);

        // Sound with 1024 points in time that only fill the decoder.
        let samples = [-1024, 0, 1024].map(|time| SampleInfo::new(time, 1024));
        let track = write(format, TrackSettings::new(48_000, aac()), &samples);
        let expected = [-1024, 0, 1024].map(|time| (time, time, 1024));
        assert_eq!(times(&track), expected);
        assert_eq!(track.duration(), 2048);
        assert_eq!(track.edits().len(), 1);
    }
}

#[test]
fn a_track_can_start_late() {
    let samples = [info(700, 700, 40, true), info(740, 740, 40, true)];
    let track = write(Format::Mp4, TrackSettings::new(1000, h264()), &samples);
    assert_eq!(times(&track), [(700, 700, 40), (740, 740, 40)]);
    assert_eq!(track.duration(), 780);
    assert_eq!(track.edits()[0].start, None);
}

#[test]
fn decoding_moves_before_presentation() {
    // An encoder that counts decoding from 0 although pictures change places.
    let samples = [
        info(0, 0, 10, true),
        info(30, 10, 10, false),
        info(10, 20, 10, false),
        info(20, 30, 10, false),
    ];
    let track = write(Format::Mp4, TrackSettings::new(100, h264()), &samples);
    let expected = [(0, -10, 10), (30, 0, 10), (10, 10, 10), (20, 20, 10)];
    assert_eq!(times(&track), expected);
    assert_eq!(track.duration(), 40);
}

#[test]
fn durations_follow_the_times() {
    let samples = [
        info(0, 0, 1, true),
        info(5, 5, 1, true),
        info(5, 5, 1, true),
        info(30, 30, 7, true),
    ];
    let track = write(Format::Mp4, TrackSettings::new(100, h264()), &samples);
    let durations: Vec<_> = track.samples().map(|sample| sample.duration).collect();
    assert_eq!(durations, [5, 0, 25, 7]);
    assert!(track.edits().is_empty());
}

#[test]
fn settings_are_kept() {
    for format in FORMATS {
        for rotation in [0, 90, 180, 270] {
            let description = h264().with_pixel_aspect(4, 3);
            let settings = TrackSettings::new(100, description)
                .with_language(*b"ger")
                .with_rotation(rotation)
                .with_enabled(false);
            let track = write(format, settings, &[SampleInfo::new(0, 1)]);
            assert_eq!(track.kind(), TrackKind::Video);
            assert_eq!(track.rotation(), rotation);
            assert_eq!(track.language(), Some("ger"));
            assert!(!track.is_enabled());
            let video = track.descriptions()[0].video().unwrap();
            assert_eq!((video.width, video.height), (64, 48));
            assert_eq!(video.pixel_aspect, (4, 3));
        }
    }
}

#[test]
fn colors_change_with_the_format() {
    let color = |description: &SampleDescription| {
        let color = description.extension(FourCc(*b"colr"));
        color.unwrap().to_vec()
    };
    let mp4 = b"nclx\0\x01\0\x01\0\x01\0";
    let mov = b"nclc\0\x01\0\x01\0\x01";
    for given in [&mp4[..], mov] {
        for (format, expected) in [(Format::Mp4, &mp4[..]), (Format::Mov, mov)] {
            let description = h264().with_extension(FourCc(*b"colr"), given);
            let settings = TrackSettings::new(100, description);
            let track = write(format, settings, &[SampleInfo::new(0, 1)]);
            assert_eq!(color(&track.descriptions()[0]), expected);
        }
    }
    // MOV has no other way to tell about the full range.
    let full = b"nclx\0\x01\0\x01\0\x01\x80";
    let description = h264().with_extension(FourCc(*b"colr"), full);
    let settings = TrackSettings::new(100, description);
    let track = write(Format::Mov, settings, &[SampleInfo::new(0, 1)]);
    assert_eq!(color(&track.descriptions()[0]), full);
}

#[test]
fn all_codecs() {
    use Codec::{
        ALaw, Aac, Ac3, Alac, Av1, Dts, Eac3, Flac, H263, H264, Hevc, Jpeg, Mp3, Mpeg1Video,
        Mpeg2Video, Mpeg4Video, MuLaw, Opus, ProRes, Vorbis, Vp8, Vp9,
    };
    const BOTH: [bool; 2] = [true, true];
    const MP4: [bool; 2] = [true, false];
    const MOV: [bool; 2] = [false, true];
    let config = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let video = [
        (H264, true, BOTH),
        (Hevc, true, BOTH),
        (Av1, true, BOTH),
        (Vp8, true, BOTH),
        (Vp9, true, BOTH),
        (Mpeg4Video, true, BOTH),
        (Mpeg2Video, false, BOTH),
        (Mpeg1Video, false, BOTH),
        (Jpeg, false, BOTH),
        (H263, true, BOTH),
        (ProRes, false, MOV),
    ];
    let audio = [
        (Aac, true, BOTH),
        (Mp3, false, BOTH),
        (Ac3, true, BOTH),
        (Eac3, true, BOTH),
        (Alac, true, BOTH),
        (Dts, true, MP4),
        (Dts, false, MP4),
        (Opus, true, MP4),
        (Vorbis, true, MP4),
        (Flac, true, MP4),
        (MuLaw, false, MOV),
        (ALaw, false, MOV),
    ];
    let config = |has_config| if has_config { &config[..] } else { &[] };
    let mut cases = Vec::new();
    for (codec, has_config, formats) in video {
        let config = config(has_config);
        let description = SampleDescription::for_video(codec, config, 640, 480);
        cases.push((description, formats));
    }
    for (codec, has_config, formats) in audio {
        for rate in [22_050, 48_000, 96_000] {
            let is_law = matches!(codec, MuLaw | ALaw);
            if is_law && rate == 96_000 {
                continue;
            }
            let config = config(has_config);
            let description = SampleDescription::for_audio(codec, config, 2, rate);
            cases.push((description, formats));
        }
    }
    for (description, formats) in cases {
        let mut files = Vec::new();
        for (format, is_possible) in FORMATS.into_iter().zip(formats) {
            let what = format!("{:?} in {format:?}", description.codec());
            let mut writer = writer(format);
            let settings = TrackSettings::new(1000, description.clone());
            let track = match writer.add_track(settings) {
                Ok(track) if is_possible => track,
                Err(Error::Unsupported(_)) if !is_possible => continue,
                other => panic!("{what}: {other:?}"),
            };
            writer
                .write_sample(track, SampleInfo::new(0, 10), &[7; 20])
                .unwrap();
            files.push((what, finish(writer)));
        }
        // In MOV, H.263 has no configuration, which MP4 needs.
        if description.codec() == H263 {
            files.pop();
        }
        // Changing the format gives the same as writing it at once.
        if let [(_, mp4), (_, mov)] = &files[..] {
            let new = [copy(mov, Format::Mp4), copy(mp4, Format::Mov)];
            let new = new.map(|file| ("copy".to_string(), file.unwrap()));
            files.extend(new);
        }
        for (what, data) in files {
            let reader = open(&data).unwrap();
            let track = &reader.tracks()[0];
            let read = &track.descriptions()[0];
            assert_eq!(read.codec(), description.codec(), "{what}");
            assert_eq!(read.config(), description.config(), "{what}");
            assert_eq!(read.video(), description.video(), "{what}");
            if let (Some(read), Some(audio)) = (read.audio(), description.audio()) {
                assert_eq!(read.channels, audio.channels, "{what}");
                // MP4 has no room for higher ones.
                if audio.sample_rate < 65_536 || reader.format() == Format::Mov {
                    let rates = [audio.sample_rate, 1000];
                    assert!(rates.contains(&read.sample_rate), "{what}");
                }
            }
            assert_eq!(track.sample_count(), 1, "{what}");
            assert_eq!(track.sample(0).unwrap().size, 20, "{what}");
        }
    }
}

#[test]
fn uncompressed_audio() {
    let mut count = 0;
    for bits in [8, 16, 24, 32, 64] {
        for flags in 0..8 {
            let pcm = PcmFormat {
                bits,
                is_float: flags & 1 != 0,
                is_signed: flags & 2 != 0,
                is_big_endian: flags & 4 != 0,
            };
            if pcm.is_float && (bits < 32 || !pcm.is_signed) || bits == 64 && !pcm.is_float {
                continue;
            }
            // The order does not matter with one byte.
            if bits == 8 && !pcm.is_big_endian {
                continue;
            }
            for (channels, rate) in [(1, 8000), (2, 48_000), (6, 48_000), (2, 192_000)] {
                for format in FORMATS {
                    let what = format!("{pcm:?}, {channels} channels, {rate} Hz, {format:?}");
                    let description = SampleDescription::for_pcm(pcm, channels, rate);
                    let mut writer = writer(format);
                    let settings = TrackSettings::new(rate, description);
                    let is_possible = format == Format::Mov || bits > 8 && pcm.is_signed;
                    let track = match writer.add_track(settings) {
                        Ok(track) if is_possible => track,
                        Err(Error::Unsupported(_)) if !is_possible => continue,
                        other => panic!("{what}: {other:?}"),
                    };
                    // Blocks of different lengths.
                    let frame = (bits / 8 * channels) as usize;
                    let mut random = Random(5);
                    let mut data = Vec::new();
                    let mut time = 0;
                    for frames in [1000, 1, 3000, 77] {
                        let block = (0..frames * frame).map(|_| random.below(256) as u8);
                        let block: Vec<u8> = block.collect();
                        let info = SampleInfo::new(time, frames as u32);
                        writer.write_sample(track, info, &block).unwrap();
                        data.extend(block);
                        time += frames as i64;
                    }
                    let file = finish(writer);
                    let mut reader = open(&file).unwrap();
                    let track = &reader.tracks()[0];
                    assert_eq!(track.duration(), 4078, "{what}");
                    let audio = track.descriptions()[0].audio().unwrap();
                    assert_eq!(audio.pcm, Some(pcm), "{what}");
                    assert_eq!((audio.channels, audio.sample_rate), (channels, rate));
                    let mut read = Vec::new();
                    while let Some(packet) = reader.next_packet().unwrap() {
                        read.extend(packet.data);
                    }
                    assert!(read == data, "{what}");
                    count += 1;
                }
            }
        }
    }
    assert!(count > 80, "{count}");
}

#[test]
fn several_descriptions() {
    let hevc = SampleDescription::for_video(Codec::Hevc, &[1, 9], 32, 24);
    let settings = TrackSettings::new(100, h264()).with_description(hevc);
    let samples: Vec<_> = [0, 0, 1, 1, 0]
        .iter()
        .zip(0..)
        .map(|(&description, time)| SampleInfo {
            description,
            ..SampleInfo::new(time, 1)
        })
        .collect();
    let track = write(Format::Mp4, settings, &samples);
    let read: Vec<_> = track.samples().map(|sample| sample.description).collect();
    assert_eq!(read, [0, 0, 1, 1, 0]);
    assert_eq!(track.descriptions()[1].codec(), Codec::Hevc);
}

#[test]
fn opus_tells_how_early_to_start() {
    let config = [0, 2, 1, 56, 0, 0, 0xbb, 0x80, 0, 0, 0];
    let description = SampleDescription::for_audio(Codec::Opus, &config, 2, 48_000);
    let mut writer = writer(Format::Mp4);
    let settings = TrackSettings::new(48_000, description);
    let track = writer.add_track(settings).unwrap();
    for time in 0..10 {
        let info = SampleInfo::new(time * 960, 960);
        writer.write_sample(track, info, &[0]).unwrap();
    }
    let data = finish(writer);
    // Four packets of 20 ms.
    let groups = contents(&data, b"sgpd").unwrap();
    assert_eq!(groups, b"\x01\0\0\0roll\0\0\0\x02\0\0\0\x01\xff\xfc");
}

/// Keeps edits, also those that the times of samples do not show.
#[test]
fn copied_tracks_keep_their_edits() {
    let mut writer = writer(Format::Mp4);
    let track = writer.add_track(TrackSettings::new(100, h264())).unwrap();
    for time in 0..10 {
        let info = SampleInfo::new(time - 2, 1);
        writer.write_sample(track, info, &[1]).unwrap();
    }
    let mut data = finish(writer);
    // Shows less than there is: units 2 to 7, at half speed.
    let elst = data.windows(4).position(|kind| kind == b"elst").unwrap();
    data[elst + 15] = 5;
    data[elst + 20..elst + 24].copy_from_slice(&0x8000u32.to_be_bytes());
    for format in FORMATS {
        let copied = copy(&data, format).unwrap();
        let [old, new] = [&data, &copied].map(|data| open(data).unwrap());
        assert_eq!(new.tracks()[0].edits(), old.tracks()[0].edits());
        assert_eq!(new.tracks()[0].edits()[0].rate, 0x8000);
        assert_eq!(new.duration(), Duration::from_millis(50));
        assert_eq!(times(&new.tracks()[0]), times(&old.tracks()[0]));
    }
}

#[test]
fn mistakes_are_errors() {
    let mut writer = writer(Format::Mp4);
    let mut add = |settings| writer.add_track(settings).unwrap_err();
    let is_input = |error| matches!(error, Error::InvalidInput(_));
    assert!(is_input(add(TrackSettings::new(0, h264()))));
    let settings = TrackSettings::new(100, h264());
    assert!(is_input(add(settings.clone().with_language(*b"E  "))));
    let video = |config: &[u8]| SampleDescription::for_video(Codec::H264, config, 64, 48);
    let description = |description| TrackSettings::new(100, description);
    assert!(is_input(add(description(video(&[])))));
    assert!(is_input(add(description(video(&[0, 0, 0, 1, 0x67])))));
    let other = h264().with_format(FourCc(*b"hvc1"));
    assert!(is_input(add(description(other))));
    let empty = SampleDescription::for_video(Codec::H264, &[1], 0, 48);
    assert!(is_input(add(description(empty))));

    let track = writer.add_track(settings).unwrap();
    let pcm = SampleDescription::for_pcm(S16, 2, 100);
    let sound = writer.add_track(TrackSettings::new(100, pcm)).unwrap();
    let info = SampleInfo::new(5, 1);
    writer.write_sample(track, info, &[1]).unwrap();
    let mut write = |track, info, data: &[u8]| {
        let error = writer.write_sample(track, info, data).unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)), "{error}");
    };
    write(2, info, &[1]);
    write(track, SampleInfo::new(4, 1), &[1]);
    let description = 1;
    write(
        track,
        SampleInfo {
            description,
            ..info
        },
        &[1],
    );
    write(sound, info, &[1, 2, 3]);
    write(sound, info, &[]);
    write(sound, SampleInfo { time: 6, ..info }, &[1, 2, 3, 4]);
    for (time, decode_time) in [(i64::MAX, 5), (i64::MIN, i64::MAX), (1 << 40, 1 << 40)] {
        let info = SampleInfo {
            time,
            decode_time,
            ..info
        };
        let error = writer.write_sample(track, info, &[1]).unwrap_err();
        assert!(matches!(error, Error::Unsupported(_)), "{error}");
    }
    // None of these is in the file.
    writer
        .write_sample(track, SampleInfo::new(6, 1), &[2])
        .unwrap();
    let data = finish(writer);
    let mut reader = open(&data).unwrap();
    assert_eq!(reader.tracks()[0].sample_count(), 2);
    assert_eq!(reader.tracks()[1].sample_count(), 0);
    assert_eq!(reader.read_sample(0, 1).unwrap(), [2]);

    let empty = self::writer(Format::Mp4).finish();
    assert!(matches!(empty, Err(Error::InvalidInput(_))));
}

#[test]
fn a_file_can_start_later() {
    let mut out = Cursor::new(b"before".to_vec());
    out.set_position(6);
    let mut writer = Writer::new(out, Format::Mov).unwrap();
    let track = writer.add_track(TrackSettings::new(1, h264())).unwrap();
    writer
        .write_sample(track, SampleInfo::new(0, 1), b"abc")
        .unwrap();
    let data = writer.finish().unwrap().into_inner();
    assert_eq!(&data[..6], b"before");
    let mut reader = open(&data[6..]).unwrap();
    assert_eq!(reader.read_sample(0, 0).unwrap(), b"abc");
}

/// Has no room for more than some bytes.
struct Full(File, u64);

impl Write for Full {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self.0.position() + data.len() as u64 > self.1 {
            true => Err(io::ErrorKind::StorageFull.into()),
            false => self.0.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Full {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

#[test]
fn failures_are_not_hidden() {
    let out = Full(Cursor::new(Vec::new()), 50_000);
    let mut writer = Writer::new(out, Format::Mp4).unwrap();
    let track = writer.add_track(TrackSettings::new(1, h264())).unwrap();
    let mut write = |time| writer.write_sample(track, SampleInfo::new(time, 1), &[0; 9000]);
    let failed = (0..10).position(|time| write(time).is_err()).unwrap();
    assert!((3..7).contains(&failed), "{failed}");
    // Even if there is room again.
    let more = writer.write_sample(track, SampleInfo::new(20, 1), &[]);
    assert!(matches!(more, Err(Error::Io(_))));
    assert!(matches!(writer.finish(), Err(Error::Io(_))));
}

/// Keeps short writes, and takes long ones for zeros.
#[derive(Default)]
struct Sparse {
    position: u64,
    length: u64,
    parts: Vec<(u64, Vec<u8>)>,
}

impl Write for Sparse {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() < 1 << 20 {
            self.parts.push((self.position, data.to_vec()));
        }
        self.position += data.len() as u64;
        self.length = self.length.max(self.position);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Sparse {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let left = self.length.saturating_sub(self.position);
        let size = (data.len() as u64).min(left) as usize;
        data[..size].fill(0);
        for (start, part) in &self.parts {
            for (&byte, at) in part.iter().zip(*start..) {
                let index = at.checked_sub(self.position);
                if let Some(index) = index.filter(|&index| index < size as u64) {
                    data[index as usize] = byte;
                }
            }
        }
        self.position += size as u64;
        Ok(size)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.position = match to {
            SeekFrom::Start(position) => position,
            SeekFrom::End(distance) => self.length.saturating_add_signed(distance),
            SeekFrom::Current(distance) => self.position.saturating_add_signed(distance),
        };
        Ok(self.position)
    }
}

#[test]
fn more_than_4_gib() {
    for format in FORMATS {
        let mut writer = Writer::new(Sparse::default(), format).unwrap();
        // Long enough for times with 64 bits too.
        let settings = TrackSettings::new(1_000_000_000, h264());
        let track = writer.add_track(settings).unwrap();
        let data = vec![0; 1 << 28];
        for time in 0..17 {
            let info = SampleInfo::new(time * 1_000_000_000, 1_000_000_000);
            writer.write_sample(track, info, &data).unwrap();
        }
        let info = SampleInfo::new(17_000_000_000, 1_000_000_000);
        writer.write_sample(track, info, b"the end").unwrap();
        let mut file = writer.finish().unwrap();
        assert!(file.length > 17 << 28);
        file.position = 0;
        let mut reader = Reader::open(file).unwrap();
        assert_eq!(reader.duration(), Duration::from_secs(18));
        assert_eq!(reader.tracks()[0].sample_count(), 18);
        assert_eq!(reader.read_sample(0, 17).unwrap(), b"the end");
    }
}

#[test]
fn damaged_files_can_be_copied() {
    let mut random = Random(2);
    let mut count = 0;
    for name in CLIPS {
        let data = clip(name);
        for _ in 0..300 {
            let mut data = data.clone();
            random.damage(&mut data);
            for format in FORMATS {
                let Ok(copied) = copy(&data, format) else {
                    continue;
                };
                count += 1;
                open(&copied).unwrap();
            }
        }
    }
    assert!(count > 300, "{count}");
}
