//! Compares small files with what FFmpeg reads from them, see
//! `data/generate.sh`.

mod common;

use std::fmt::Write;
use std::time::Duration;

use common::{CLIPS, Random, clip, clip_with_edits, crc32, open, read_all};
use mp4_tracer::{Codec, TrackKind, is_mp4};

#[test]
fn packets_match_ffmpeg() {
    for name in CLIPS {
        let data = clip(name);
        let mut reader = open(&data).unwrap();
        let mut lines = vec![String::new(); reader.tracks().len()];
        while let Some(packet) = reader.next_packet().unwrap() {
            let sample = packet.sample;
            writeln!(
                lines[packet.track],
                "{} {} {} {} {} {}__ CRC32:{:08x}",
                packet.track,
                sample.time,
                sample.decode_time,
                sample.size,
                sample.offset,
                if sample.is_key { 'K' } else { '_' },
                crc32(&packet.data),
            )
            .unwrap();
        }
        let expected = String::from_utf8(clip(&format!("{name}.packets"))).unwrap();
        assert_eq!(lines.concat(), expected, "{name}");
    }
}

#[test]
fn tracks_are_described() {
    for name in CLIPS {
        let data = clip(name);
        assert!(is_mp4(&data), "{name}");
        let reader = open(&data).unwrap();
        let [video, audio] = reader.tracks() else {
            panic!("{name}: {} tracks", reader.tracks().len());
        };
        assert_eq!(video.kind(), TrackKind::Video);
        assert_eq!(audio.kind(), TrackKind::Audio);
        assert!(video.is_enabled() && audio.is_enabled());
        assert_eq!(video.rotation(), 0);

        let description = &video.descriptions()[0];
        assert_eq!(description.codec(), Codec::H264);
        assert_eq!(description.format().to_string(), "avc1");
        let info = description.video().unwrap();
        assert_eq!((info.width, info.height), (64, 48));
        // Version, and four bytes for the length of NAL units.
        let config = description.config().unwrap();
        assert_eq!((config[0], config[4]), (1, 0xff));

        let description = &audio.descriptions()[0];
        let info = description.audio().unwrap();
        assert_eq!(info.channels, 1);
        if name.ends_with("mov") {
            assert_eq!(description.codec(), Codec::Pcm);
            assert_eq!(info.sample_rate, 8000);
            let pcm = info.pcm.unwrap();
            assert_eq!((pcm.bits, pcm.is_float, pcm.is_signed), (16, false, true));
            assert!(!pcm.is_big_endian);
        } else {
            assert_eq!(description.codec(), Codec::Aac);
            assert_eq!(info.sample_rate, 16000);
            // AAC-LC with 16 kHz and one channel.
            assert_eq!(&description.config().unwrap()[..2], [0x14, 0x08]);
        }
    }
    let data = clip("clip.mp4");
    let reader = open(&data).unwrap();
    assert_eq!(reader.tracks()[0].language(), None);
    assert_eq!(reader.tracks()[1].language(), Some("fre"));
    assert_eq!(reader.duration(), Duration::from_secs(1));
}

#[test]
fn seeking_goes_to_key_frames() {
    let data = clip("clip.mp4");
    let mut reader = open(&data).unwrap();
    // There is a key frame every half second.
    for (millis, expected) in [(0, 0), (499, 0), (500, 500), (700, 500), (9000, 500)] {
        reader.select(&[0]);
        reader.seek(Duration::from_millis(millis));
        let packet = reader.next_packet().unwrap().unwrap();
        assert!(packet.sample.is_key);
        let time = reader.tracks()[0].nanoseconds(packet.sample.time);
        assert_eq!(time, expected * 1_000_000, "{millis} ms");
    }
    // The sound continues where it should, too.
    reader.select(&[0, 1]);
    reader.seek(Duration::from_millis(700));
    let mut starts = [None; 2];
    while let Some(packet) = reader.next_packet().unwrap() {
        let time = reader.tracks()[packet.track].nanoseconds(packet.sample.time);
        starts[packet.track].get_or_insert(time);
    }
    assert_eq!(starts[0], Some(500_000_000));
    let sound = starts[1].unwrap();
    assert!((636_000_000..=700_000_000).contains(&sound), "{sound}");
}

#[test]
fn selected_tracks_advance_together() {
    let data = clip("clip.mp4");
    let mut reader = open(&data).unwrap();
    let mut last = i64::MIN;
    let mut counts = [0; 2];
    while let Some(packet) = reader.next_packet().unwrap() {
        let time = reader.tracks()[packet.track].nanoseconds(packet.sample.decode_time);
        assert!(time >= last);
        last = time;
        counts[packet.track] += 1;
    }
    assert_eq!(counts[0], reader.tracks()[0].sample_count());
    assert_eq!(counts[1], reader.tracks()[1].sample_count());
}

#[test]
fn files_that_end_early_give_what_they_have() {
    for name in CLIPS {
        let data = clip(name);
        for length in (0..data.len()).step_by(7) {
            read_all(&data[..length]);
        }
    }
    // The header comes first in this one.
    let data = clip("clip-pcm.mov");
    let all = read_all(&data);
    let half = read_all(&data[..data.len() / 2]);
    assert!(half > 5 && half < all, "{half} of {all}");
    let data = clip("clip-fragments.mp4");
    let half = read_all(&data[..data.len() / 2]);
    assert!(half > 5 && half < read_all(&data), "{half}");
}

#[test]
fn damaged_files_do_not_panic() {
    let mut random = Random(1);
    let mut clips = CLIPS.map(clip).to_vec();
    clips.push(clip_with_edits());
    for data in clips {
        for _ in 0..1000 {
            let mut data = data.clone();
            random.damage(&mut data);
            read_all(&data);
        }
    }
}
