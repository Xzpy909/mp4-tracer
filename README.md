<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/mp4-tracer-logo-dark.svg">
    <img src="assets/mp4-tracer-logo-light.svg" alt="mp4-tracer" width="480">
  </picture>
</p>

# mp4-tracer

Reads and writes MP4 and MOV files, in safe Rust with no dependencies. It finds
the video, sound and text tracks of a file and gives their contents to a decoder.
It also makes new files from what an encoder returns, and copies tracks from one
file to another. It does not decode or encode anything itself.

It is written from the public specifications: the ISO base media file format
(ISO/IEC 14496-12) and Apple's QuickTime File Format.

## Reading

| | |
|---|---|
| Files | MP4, M4A, MOV and similar, with the header at the start or at the end, and fragmented files |
| Video | H.264, HEVC, AV1, VP8, VP9, MPEG-1, MPEG-2, MPEG-4, H.263, ProRes, JPEG |
| Sound | AAC, MP3, AC-3, E-AC-3, DTS, Opus, Vorbis, FLAC, ALAC, uncompressed audio, µ-law, A-law |
| Other codecs | Samples and the type in the file, without the decoder configuration |
| Times | Presentation and decoding times |
| Edit lists | Cuts, pauses, repeated parts and late starts, also when seeking |
| Seeking | To the last key frame before a time |
| Metadata | Titles and other tags, and covers, in the ways of iTunes and QuickTime |
| Chapters | Text tracks and the list of Nero |
| Also | Size, pixel aspect, rotation, language, names of tracks |

Files that are damaged or cut short give what is still there. A recording that
was interrupted before its header was written cannot be read.

Not supported: compressed headers and data in other files, both of which only
very old MOV files have, and encrypted tracks. Parts of an edit list with another
speed are played at the normal one.

```rust
use std::{fs::File, time::Duration};
use mp4_tracer::{Reader, TrackKind};

let mut reader = Reader::open(File::open("clip.mp4")?)?;
let mut tracks = reader.tracks().iter();
let video = tracks.position(|track| track.kind() == TrackKind::Video).unwrap();

// What the decoder needs to know first, for example the contents of `avcC`.
let config = reader.tracks()[video].descriptions()[0].config();

reader.select(&[video]);
reader.seek(Duration::from_secs(10));
while let Some(packet) = reader.next_packet()? {
    // `packet.data` is one picture as it is in the file, and
    // `packet.sample.time` is when to show it. If `packet.shown` is `None`, it
    // is only there because others need it to be decoded.
}
```

With [r264-tracer](https://github.com/Xzpy909/r264-tracer), `config` goes to
`Decoder::configure`, and each packet to
`Decoder::decode_sample(&packet.data, Some(packet.sample.time))`. Call
`Decoder::reset` after a seek.

For what the file says about itself:

```rust
let metadata = reader.metadata();
let title = metadata.text(TagKind::Title);
let cover = metadata.cover(); // JPEG or PNG
for chapter in reader.chapters()? {
    println!("{:?} {}", chapter.start, chapter.title);
}
```

Chapters can have tracks of their own, with names or pictures. An app should not
offer them as subtitles or video, so check `Track::is_chapters`.

Long fragmented files on a slow disk or a network open much faster with
`Reader::open_indexed`, if they have an index. It reads fragments only when they
are needed, so `Track::samples` does not have all samples then.

If a track has several descriptions, `packet.sample.description` tells which one
a sample needs.

To see what is in a file:

```sh
cargo run --release --example info -- clip.mp4
```

## Writing

```rust
use std::fs::File;
use mp4_tracer::{Codec, Format, SampleDescription, SampleInfo, TrackSettings, Writer};

let mut writer = Writer::new(File::create("new.mp4")?, Format::Mp4)?;
// `avcc` is the contents of `avcC`, and there are 30 pictures per second.
let description = SampleDescription::for_video(Codec::H264, &avcc, 1920, 1080);
let video = writer.add_track(TrackSettings::new(30, description))?;

for (time, picture) in (0..).zip(pictures) {
    let info = SampleInfo { is_key: picture.is_key, ..SampleInfo::new(time, 1) };
    writer.write_sample(video, info, &picture.data)?;
}
writer.finish()?;
```

To copy tracks from another file without encoding them again, also from MOV to
MP4 or the other way:

```rust
let mut reader = Reader::open(File::open("clip.mov")?)?;
let mut writer = Writer::new(File::create("new.mp4")?, Format::Mp4)?;
writer.copy(&mut reader, &[0, 1])?;
writer.finish()?;
```

The example `copy` does this for a whole file:

```sh
cargo run --release --example copy -- clip.mov new.mp4
```

| | |
|---|---|
| Both formats | H.264, HEVC, AV1, VP8, VP9, MPEG-1, MPEG-2, MPEG-4, H.263, JPEG, AAC, MP3, AC-3, E-AC-3, ALAC, uncompressed audio |
| Only MP4 | Opus, Vorbis, FLAC, DTS |
| Only MOV | ProRes, µ-law, A-law, uncompressed audio with 8 bits or unsigned |
| Other codecs | Copying to a file of the same format |
| Also | B-frames, late starts, rotation, language, pixel aspect, colors, files over 4 GiB |

Copies keep the edit lists, titles and other metadata, covers and chapters.
`Writer::set_metadata` and `Writer::set_chapters` set others, also in new files.
Of chapters in several languages, only one remains. Encrypted tracks cannot be
copied.

The header comes at the end of the file, so a file without `finish` cannot be
read. Fragmented files are not written.

## Plan

1. **Reading** (done): tracks, samples, times and seeking, in MP4, MOV and
   fragmented files.
2. **More from the file** (done): edit lists with several parts, titles and other
   metadata, cover pictures and chapters, also in copies.
3. **Speed** (done): opening long files with less memory, and fragmented files
   from their index.
4. **Writing** (done): new files from encoded samples, and copies of tracks.

## Tests

`cargo test` needs nothing but Rust. The files in `tests/data` were made with
`tests/data/generate.sh` from synthetic pictures and sound, and are compared with
what FFmpeg reads from them. `tests/structure.rs` builds files by hand for what
FFmpeg does not write, and `tests/write.rs` writes files and reads them again.

Larger tests run on request. One makes 80 files with FFmpeg, in many layouts
and with many codecs, and compares every sample. Then it copies each to MP4 and
MOV, and compares what FFmpeg decodes from the copies:

```sh
cargo test --release --test ffmpeg_sweep -- --ignored
```

This also compares what is presented of files with several edits, and tags and
chapters.

The other reads and copies damaged files with overflow checks on, and fails if any of them
causes a panic:

```sh
cargo test --profile fuzz --test fuzz -- --ignored --nocapture
```

## License

Either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

Copyright 2026 xzpy, see [NOTICE](NOTICE).
