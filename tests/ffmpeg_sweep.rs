//! Makes files with many codecs and layouts, and compares with what `ffprobe`
//! reads from them. Then copies them to new files, which FFmpeg has to read and
//! decode in the same way. This needs FFmpeg:
//!
//! ```sh
//! cargo test --release --test ffmpeg_sweep -- --ignored --nocapture
//! ```

mod common;

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{copy, crc32, open, replace_edits};
use mp4_tracer::{Codec, Error, Format, TagKind, Track};

const X264: &str = "-c:v libx264 -g 8 -bf 2 -pix_fmt yuv420p";

/// Position, size, time, decoding time, whether it is a key frame, and CRC-32.
type Packet = (u64, u64, i64, i64, bool, String);

fn run(program: &str, arguments: &str, path: &Path) -> Vec<u8> {
    let mut command = Command::new(program);
    command.args(["-v", "error"]);
    command.args(arguments.split_whitespace()).arg(path);
    let output = command.output().expect("FFmpeg is not installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments}: {errors}");
    output.stdout
}

fn packets_of_ffmpeg(path: &Path) -> Vec<Vec<Packet>> {
    let arguments = "-show_data_hash crc32 -of compact=p=0 -show_entries \
        packet=stream_index,pts,dts,size,pos,flags,data_hash";
    let output = String::from_utf8(run("ffprobe", arguments, path)).unwrap();
    let mut streams = Vec::new();
    for line in output.lines().filter(|line| !line.is_empty()) {
        let field = |name: &str| {
            let mut fields = line.split('|').filter_map(|field| field.split_once('='));
            let found = fields.find(|field| field.0 == name);
            found.unwrap_or_else(|| panic!("{name} in {line}")).1
        };
        let stream: usize = field("stream_index").parse().unwrap();
        if streams.len() <= stream {
            streams.resize(stream + 1, Vec::new());
        }
        streams[stream].push((
            field("pos").parse().unwrap(),
            field("size").parse().unwrap(),
            field("pts").parse().unwrap(),
            field("dts").parse().unwrap(),
            field("flags").starts_with('K'),
            field("data_hash").replace("CRC32:", ""),
        ));
    }
    streams
}

/// Where the data of a stream is, without where one packet ends and the next
/// begins.
fn ranges(packets: &[Packet]) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for packet in packets {
        match ranges.last_mut() {
            Some(last) if last.1 == packet.0 => last.1 += packet.1,
            _ => ranges.push((packet.0, packet.0 + packet.1)),
        }
    }
    ranges
}

fn compare(name: &str, path: &Path, expected_codecs: &[Codec]) {
    let data = std::fs::read(path).unwrap();
    let mut reader = open(&data).unwrap();
    let codec = |track: &Track| track.descriptions()[0].codec();
    let codecs: Vec<_> = reader.tracks().iter().map(codec).collect();
    assert_eq!(codecs, expected_codecs, "{name}");

    let mut ours = vec![Vec::new(); codecs.len()];
    while let Some(packet) = reader.next_packet().unwrap() {
        let sample = packet.sample;
        ours[packet.track].push((
            sample.offset,
            sample.size.into(),
            sample.time,
            sample.decode_time,
            sample.is_key,
            format!("{:08x}", crc32(&packet.data)),
        ));
    }
    let mut theirs = packets_of_ffmpeg(path);
    for (index, (ours, theirs)) in ours.iter().zip(&mut theirs).enumerate() {
        // FFmpeg makes other blocks of audio with a constant rate.
        if ours.len() != theirs.len() {
            assert!(index == 1, "{name}: {} of {}", ours.len(), theirs.len());
            assert_eq!(ranges(ours), ranges(theirs), "{name}");
            assert_eq!(ours[0].2, theirs[0].2, "{name}");
            continue;
        }
        // It also moves tracks that have samples to present before their
        // decoding time, so that there are none.
        let shift = theirs[0].2 - ours[0].2;
        if name.contains("negative_cts") {
            theirs.iter_mut().for_each(|packet| packet.2 -= shift);
        }
        for (number, (ours, theirs)) in ours.iter().zip(theirs.iter()).enumerate() {
            assert_eq!(ours, theirs, "{name}: track {index}, sample {number}");
        }
    }
    assert_eq!(ours.len(), theirs.len(), "{name}");
}

/// What FFmpeg decodes from a file, in one of its formats for checksums. With
/// `framemd5` these are all pictures and blocks of sound with their times.
fn decoded(path: &Path, output: &str) -> Vec<String> {
    // The path goes last, but this has to say what to do with it.
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "warning", "-threads", "1", "-i"])
        .arg(path);
    let output = command.args(output.split(' ')).arg("-").output();
    let output = output.expect("FFmpeg is not installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    let mut errors = errors.lines();
    // MP4 does not tell where the channels belong.
    let error = errors.find(|line| !line.contains("Guessed Channel Layout"));
    assert_eq!(error, None, "{path:?}");
    assert!(output.status.success(), "{path:?}");
    let output = String::from_utf8(output.stdout).unwrap();
    let lines = output.lines().filter(|line| !line.starts_with('#'));
    lines.map(String::from).collect()
}

/// Whether a codec cannot be in one of the formats.
fn is_impossible(codec: Codec, format: Format) -> bool {
    use Codec::{ALaw, Flac, MuLaw, Opus, Other, ProRes};
    match format {
        Format::Mp4 => matches!(codec, ProRes | MuLaw | ALaw | Other),
        Format::Mov => matches!(codec, Opus | Flac),
    }
}

/// Compares what is presented of files with several edits.
#[test]
#[ignore = "needs FFmpeg"]
fn edits_match_ffmpeg() {
    let name = format!("mp4-tracer-edits-{}.mp4", std::process::id());
    let path = std::env::temp_dir().join(name);
    let options = "-y -f lavfi -i testsrc2=size=64x48:rate=25:duration=10 \
        -f lavfi -i sine=frequency=440:sample_rate=48000:duration=10 \
        -c:v libx264 -g 25 -bf 2 -pix_fmt yuv420p -c:a aac -video_track_timescale 12800";
    run("ffmpeg", options, &path);
    let original = std::fs::read(&path).unwrap();
    // Durations in milliseconds. The first picture is at 1024 of 12800 units per
    // second, the first sound at 1024 of 48000.
    let video: fn(i32) -> i32 = |millis| 1024 + millis * 64 / 5;
    let sound: fn(i32) -> i32 = |millis| 1024 + millis * 48;
    for (name, edits) in [
        ("cut", [(3000, 0), (4000, 6000)]),
        ("cut between key frames", [(3000, 0), (4000, 5480)]),
        ("repeated", [(2000, 0), (2000, 0)]),
        ("other order", [(2000, 5000), (2000, 480)]),
    ] {
        let edits =
            [video, sound].map(|convert| edits.map(|(duration, start)| (duration, convert(start))));
        let mut with_pause = edits[0].to_vec();
        with_pause.insert(1, (1000, -1));
        for (name, video) in [
            (name.to_string(), edits[0].to_vec()),
            (format!("{name}, with a pause"), with_pause),
        ] {
            let data = replace_edits(&original, &[&video, &edits[1]]);
            std::fs::write(&path, &data).unwrap();
            let arguments = "-select_streams v -show_data_hash crc32 -of csv=p=0 \
                -show_entries packet=pts,flags,data_hash";
            let output = String::from_utf8(run("ffprobe", arguments, &path)).unwrap();
            let theirs = output.lines().filter(|line| !line.contains('D'));
            let theirs = theirs.map(|line| {
                let mut fields = line.split(',');
                let time: i64 = fields.next().unwrap().parse().unwrap();
                (time, fields.nth(1).unwrap().replace("CRC32:", ""))
            });
            let theirs: Vec<_> = theirs.collect();

            let mut reader = open(&data).unwrap();
            let mut ours = Vec::new();
            let mut sound = Vec::new();
            while let Some(packet) = reader.next_packet().unwrap() {
                match packet.shown {
                    Some(shown) if packet.track == 0 => {
                        assert_eq!(shown.start, packet.sample.time, "{name}");
                        ours.push((shown.start, format!("{:08x}", crc32(&packet.data))));
                    }
                    Some(shown) => sound.push(shown),
                    None => {}
                }
            }
            // After a part that starts between key frames, FFmpeg leaves a hole of
            // two pictures and then goes on for longer than the edit says.
            let starts_between = edits[1][1].1 % 48000 != 1024;
            let part_start =
                12800 * i64::from(video.iter().rev().skip(1).map(|e| e.0).sum::<u32>()) / 1000;
            let theirs: Vec<_> = theirs
                .into_iter()
                .map(|(time, hash)| match starts_between && time >= part_start {
                    true => (time - 1024, hash),
                    false => (time, hash),
                })
                .collect();
            assert!(ours == theirs, "{name}: {ours:?}, not {theirs:?}");
            // There is sound all the time.
            assert_eq!(sound[0].start, 0, "{name}");
            assert!(
                sound.windows(2).all(|two| two[0].end == two[1].start),
                "{name}"
            );
            let end = u64::from(edits[1][0].0 + edits[1][1].0) * 48;
            assert_eq!(sound.last().unwrap().end as u64, end, "{name}");
        }
    }
    std::fs::remove_file(&path).unwrap();
}

/// Compares tags and chapters with what FFmpeg reads.
#[test]
#[ignore = "needs FFmpeg"]
fn tags_and_chapters_match_ffmpeg() {
    let path = |name: &str| {
        let name = format!("mp4-tracer-tags-{}-{name}", std::process::id());
        std::env::temp_dir().join(name)
    };
    let source = path("source.txt");
    let mut tags = String::from(";FFMETADATA1\n");
    for (name, value) in [
        ("title", "Moonforge ☾"),
        ("artist", "Whiplash"),
        ("album", "Calypso"),
        ("genre", "Jazz"),
        ("date", "2020"),
        ("comment", "Hello"),
        ("copyright", "nobody"),
        ("track", "3/12"),
    ] {
        writeln!(tags, "{name}={value}").unwrap();
    }
    for number in 0..300 {
        let (start, end) = (number * 5, number * 5 + 5);
        let chapter = format!("TIMEBASE=1/1000\nSTART={start}\nEND={end}\ntitle=Part {number}");
        writeln!(tags, "[CHAPTER]\n{chapter}").unwrap();
    }
    std::fs::write(&source, tags).unwrap();
    let cover = path("cover.png");
    run(
        "ffmpeg",
        "-y -f lavfi -i testsrc=size=64x48 -frames:v 1",
        &cover,
    );

    for (name, options) in [
        ("a.mp4", "-map 2 -c:v:1 copy -disposition:v:1 attached_pic"),
        ("b.mov", ""),
        ("c.mov", "-movflags use_metadata_tags"),
        ("d.mp4", "-movflags use_metadata_tags+faststart"),
        ("e.mp4", "-movflags frag_keyframe"),
    ] {
        let path = path(name);
        let options = format!(
            "-y -f lavfi -i testsrc2=size=64x48:rate=10:duration=2 -i {} -i {} \
                -map 0 -map_metadata 1 -map_chapters 1 {X264} {options}",
            source.display(),
            cover.display(),
        );
        run("ffmpeg", &options, &path);
        let data = std::fs::read(&path).unwrap();
        let mut reader = open(&data).unwrap();

        let output = run(
            "ffprobe",
            "-of default=nk=0:nw=1 -show_entries format_tags",
            &path,
        );
        let output = String::from_utf8(output).unwrap();
        let metadata = reader.metadata().clone();
        let mut count = 0;
        for (key, kind) in [
            ("title", TagKind::Title),
            ("artist", TagKind::Artist),
            ("album", TagKind::Album),
            ("genre", TagKind::Genre),
            ("date", TagKind::Date),
            ("comment", TagKind::Comment),
            ("copyright", TagKind::Copyright),
            ("encoder", TagKind::Encoder),
        ] {
            let start = format!("TAG:{key}=");
            let theirs = output.lines().find_map(|line| line.strip_prefix(&start));
            assert_eq!(metadata.text(kind), theirs, "{name}: {key}");
            count += usize::from(theirs.is_some());
        }
        assert!(count >= 7, "{name}: {output}");
        if output.contains("TAG:track=3/12") {
            assert_eq!(metadata.number(TagKind::Track), Some(3), "{name}");
        }
        let original = std::fs::read(&cover).unwrap();
        let expected = (name == "a.mp4").then_some(&original);
        assert_eq!(
            metadata.cover().map(|cover| &cover.data),
            expected,
            "{name}"
        );

        let output = run("ffprobe", "-of csv=p=0 -show_chapters", &path);
        let output = String::from_utf8(output).unwrap();
        let chapters = reader.chapters().unwrap();
        assert_eq!(chapters.len(), 300, "{name}");
        assert_eq!(output.lines().count(), 300, "{name}");
        for (ours, theirs) in chapters.iter().zip(output.lines()) {
            let theirs: Vec<_> = theirs.split(',').collect();
            let start = format!("{:.6}", ours.start.as_secs_f64());
            assert_eq!([&start, &ours.title[..]], [theirs[3], theirs[6]], "{name}");
        }
        let titles = |chapters: &str| -> Vec<String> {
            let fields = chapters.lines().map(|line| {
                let fields: Vec<_> = line.split(',').collect();
                format!("{} {}", fields[3], fields[6])
            });
            fields.collect()
        };
        for (format, extension) in [(Format::Mp4, "mp4"), (Format::Mov, "mov")] {
            let copied = copy(&data, format).unwrap();
            let path = path.with_extension(format!("copy.{extension}"));
            std::fs::write(&path, &copied).unwrap();
            let name = format!("{name}, copied to {extension}");
            let tags = run(
                "ffprobe",
                "-of default=nk=0:nw=1 -show_entries format_tags",
                &path,
            );
            let tags = String::from_utf8(tags).unwrap();
            for line in [
                "title=Moonforge ☾",
                "artist=Whiplash",
                "album=Calypso",
                "genre=Jazz",
                "date=2020",
                "comment=Hello",
                "copyright=nobody",
            ] {
                assert!(tags.contains(&format!("TAG:{line}\n")), "{name}: {tags}");
            }
            let cover = open(&copied).unwrap().metadata().cover().cloned();
            assert_eq!(cover.as_ref(), metadata.cover(), "{name}");
            let chapters = run("ffprobe", "-of csv=p=0 -show_chapters", &path);
            let chapters = String::from_utf8(chapters).unwrap();
            assert_eq!(titles(&chapters), titles(&output), "{name}");
            // No track with chapters counts as subtitles.
            let streams = run(
                "ffprobe",
                "-of csv=p=0 -show_entries stream=codec_type",
                &path,
            );
            let streams = String::from_utf8(streams).unwrap();
            assert!(!streams.contains("subtitle"), "{name}: {streams}");
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::remove_file(&source).unwrap();
    std::fs::remove_file(&cover).unwrap();
}

fn check_copies(name: &str, path: &Path, codecs: &[Codec]) {
    let data = std::fs::read(path).unwrap();
    let source = open(&data).unwrap().format();
    const FRAMES: &str = "-map 0 -f framemd5";
    let source_path = path;
    let original = decoded(path, FRAMES);
    for (format, extension) in [(Format::Mp4, "mp4"), (Format::Mov, "mov")] {
        let name = format!("{name}, copied to {extension}");
        let copied = match copy(&data, format) {
            Ok(copied) => copied,
            // FFmpeg makes a pause after the first packet here.
            Err(Error::Unsupported(_)) if name.contains("adpcm_ms -ac 2 -movflags") => continue,
            Err(Error::Unsupported(_)) if source != format => {
                let is_impossible = codecs.iter().any(|&codec| is_impossible(codec, format));
                let is_8_bit = format == Format::Mp4 && name.contains("8 ");
                assert!(is_impossible || is_8_bit, "{name}");
                continue;
            }
            Err(error) => panic!("{name}: {error}"),
        };
        let path = path.with_extension(format!("copy.{extension}"));
        std::fs::write(&path, copied).unwrap();
        compare(&name, &path, codecs);
        let copy = decoded(&path, FRAMES);
        let hashes = |lines: &[String]| {
            let hash = |line: &String| [&line[..1], line.rsplit(',').next().unwrap()].concat();
            let mut hashes: Vec<_> = lines.iter().map(hash).collect();
            // Only by the number of the stream.
            hashes.sort_by_key(|hash| hash.as_bytes()[0]);
            hashes
        };
        if name.contains("negative_cts") {
            // FFmpeg shows the pictures of the original one too late.
            assert!(hashes(&copy) == hashes(&original), "{name}");
        } else if name.contains("frag_every_frame") {
            // It leaves out sound of the original with the same time twice.
            let is_there = |line| copy.contains(line);
            assert!(original.iter().all(is_there), "{name}");
        } else if copy != original {
            // Uncompressed audio can come in other blocks.
            assert!(name.contains("-c:a pcm"), "{name}");
            let pictures = |lines: &[String]| -> Vec<String> {
                let pictures = lines.iter().filter(|line| line.starts_with('0'));
                pictures.cloned().collect()
            };
            assert!(pictures(&copy) == pictures(&original), "{name}");
            const SOUND: &str = "-map 0:a -f md5";
            // FFmpeg writes a wrong number of bits here, and then reads noise.
            // The copy has the right one.
            let is_noise = source == Format::Mp4 && name.contains("pcm_s24");
            let is_same = decoded(&path, SOUND) == decoded(source_path, SOUND);
            assert_eq!(is_same, !is_noise, "{name}");
        }
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn matches_ffmpeg() {
    use Codec::{
        ALaw, Aac, Ac3, Alac, Av1, Eac3, Flac, Hevc, Jpeg, Mp3, Mpeg2Video, Mpeg4Video, MuLaw,
        Opus, Other, Pcm, ProRes, Vp9,
    };
    const FRAGMENTS: &str = "-movflags +frag_keyframe";
    let directory = std::env::temp_dir().join(format!("mp4-tracer-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = |number: usize, extension: &str| -> PathBuf {
        directory.join(format!("clip{number}.{extension}"))
    };
    let mut files = Vec::new();
    let mut check = |extension: &'static str, options: &str, codecs: [Codec; 2]| {
        files.push((extension, options.to_string(), codecs));
    };
    let make = |number: usize, extension: &str, options: &str, codecs: [Codec; 2]| {
        let input = "-y -f lavfi -i testsrc2=size=64x48:rate=10:duration=2 \
            -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2";
        let path = path(number, extension);
        run("ffmpeg", &format!("{input} {options}"), &path);
        let name = format!("{extension} {options} ");
        compare(&name, &path, &codecs);
        check_copies(&name, &path, &codecs);
        std::fs::remove_file(&path).unwrap();
    };

    // Layouts of the file.
    for extension in ["mp4", "mov"] {
        for layout in [
            "",
            "-movflags +faststart",
            FRAGMENTS,
            "-movflags +frag_keyframe+empty_moov",
            "-movflags +frag_keyframe+empty_moov+default_base_moof",
            "-movflags +frag_keyframe+empty_moov+separate_moof",
            "-movflags +frag_keyframe+empty_moov+omit_tfhd_offset",
            "-movflags +frag_keyframe+empty_moov+negative_cts_offsets",
            "-movflags +frag_every_frame+empty_moov",
            "-movflags +frag_keyframe+delay_moov",
            "-movflags +dash+delay_moov",
            "-use_editlist 0",
            "-video_track_timescale 90000 -movie_timescale 12345",
            "-output_ts_offset 0.7",
        ] {
            let options = format!("{X264} -c:a aac {layout}");
            check(extension, &options, [Codec::H264, Aac]);
        }
    }

    // Codecs.
    for (extension, options, codecs) in [
        (
            "mp4",
            "-c:v libx265 -x265-params log-level=0 -c:a ac3",
            [Hevc, Ac3],
        ),
        (
            "mov",
            "-c:v libx265 -x265-params log-level=0 -tag:v hvc1 -c:a eac3",
            [Hevc, Eac3],
        ),
        (
            "mp4",
            "-c:v libaom-av1 -cpu-used 8 -c:a libopus",
            [Av1, Opus],
        ),
        ("mp4", "-c:v libvpx-vp9 -c:a flac", [Vp9, Flac]),
        ("mp4", "-c:v mpeg4 -bf 2 -c:a libmp3lame", [Mpeg4Video, Mp3]),
        ("mp4", "-c:v mpeg2video -c:a alac", [Mpeg2Video, Alac]),
        ("mov", "-c:v mpeg2video -c:a libmp3lame", [Mpeg2Video, Mp3]),
        ("mov", "-c:v prores_ks -c:a alac", [ProRes, Alac]),
        ("mov", "-c:v mjpeg -c:a aac", [Jpeg, Aac]),
    ] {
        check(extension, options, codecs);
    }

    // Audio with a constant rate.
    for (audio, codec) in [
        ("pcm_u8", Pcm),
        ("pcm_s8", Pcm),
        ("pcm_s16le", Pcm),
        ("pcm_s16be", Pcm),
        ("pcm_s24le", Pcm),
        ("pcm_s24be", Pcm),
        ("pcm_s32le", Pcm),
        ("pcm_f32le", Pcm),
        ("pcm_f64be", Pcm),
        ("pcm_mulaw", MuLaw),
        ("pcm_alaw", ALaw),
        ("adpcm_ima_qt", Other),
        ("adpcm_ms", Other),
    ] {
        for more in [
            "-ac 1",
            "-ac 2",
            "-ac 2 -movflags +frag_keyframe+empty_moov",
        ] {
            check(
                "mov",
                &format!("{X264} -c:a {audio} {more}"),
                [Codec::H264, codec],
            );
        }
    }
    let high_rate = "-ar 96000 -ac 6 -c:a pcm_s24le";
    check("mov", &format!("{X264} {high_rate}"), [Codec::H264, Pcm]);
    for audio in ["pcm_s16le", "pcm_s24be", "pcm_f32le"] {
        check(
            "mp4",
            &format!("{X264} -c:a {audio} -ac 2"),
            [Codec::H264, Pcm],
        );
    }

    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            scope.spawn(|| {
                loop {
                    let number = next.fetch_add(1, Ordering::Relaxed);
                    let Some((extension, options, codecs)) = files.get(number) else {
                        break;
                    };
                    make(number, extension, options, *codecs);
                }
            });
        }
    });
    std::fs::remove_dir_all(&directory).unwrap();
    println!("{} files", files.len());
}
