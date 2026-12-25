//! Shows what is in a file, and with `--samples` also where every sample is:
//!
//! ```sh
//! cargo run --release --example info -- [--samples] clip.mp4
//! ```

use std::error::Error;
use std::fs::File;

use mp4_tracer::{Reader, TagValue};

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let count = arguments.len();
    arguments.retain(|argument| argument != "--samples");
    let shows_samples = arguments.len() < count;
    let [path] = &arguments[..] else {
        return Err("usage: info [--samples] <file>".into());
    };

    let mut reader = Reader::open(File::open(path)?)?;
    println!("{:.3} s", reader.duration().as_secs_f64());
    for tag in reader.metadata().tags() {
        match &tag.value {
            TagValue::Text(text) => println!("{:?} ({}): {text}", tag.kind, tag.name),
            TagValue::Picture(picture) => {
                let (format, size) = (picture.format, picture.data.len());
                println!("{:?} ({}): {format:?}, {size} bytes", tag.kind, tag.name);
            }
            value => println!("{:?} ({}): {value:?}", tag.kind, tag.name),
        }
    }
    for chapter in reader.chapters()? {
        println!(
            "chapter at {:.3} s: {}",
            chapter.start.as_secs_f64(),
            chapter.title
        );
    }
    for (index, track) in reader.tracks().iter().enumerate() {
        println!(
            "track {index}: {:?}, language {}, {} samples, {} keys, {:.3} s, rotation {}, enabled {}",
            track.kind(),
            track.language().unwrap_or("unknown"),
            track.sample_count(),
            track.samples().filter(|sample| sample.is_key).count(),
            track.duration() as f64 / f64::from(track.timescale()),
            track.rotation(),
            track.is_enabled(),
        );
        for description in track.descriptions() {
            print!("  {} {:?}", description.format(), description.codec());
            if let Some(video) = description.video() {
                print!(" {video:?}");
            }
            if let Some(audio) = description.audio() {
                print!(" {audio:?}");
            }
            let config = description.config().map_or(0, <[u8]>::len);
            println!(", {config} bytes of configuration");
        }
        if shows_samples {
            for sample in track.samples() {
                println!(
                    "  {} at {}, decode {}, duration {}, {} bytes at {}",
                    if sample.is_key { "key  " } else { "delta" },
                    sample.time,
                    sample.decode_time,
                    sample.duration,
                    sample.size,
                    sample.offset,
                );
            }
        }
    }
    Ok(())
}
