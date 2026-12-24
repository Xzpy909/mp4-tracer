//! Copies tracks to a new file without coding them again. The extension of the
//! new file tells whether it is MP4 or MOV:
//!
//! ```sh
//! cargo run --release --example copy -- clip.mov new.mp4 [track numbers]
//! ```

use std::error::Error;
use std::fs::File;
use std::path::Path;

use mp4_tracer::{Format, Reader, Writer};

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output, tracks @ ..] = &arguments[..] else {
        return Err("usage: copy <file> <new file> [track numbers]".into());
    };
    let mut reader = Reader::open(File::open(input)?)?;
    let mut selected = Vec::new();
    for track in tracks {
        selected.push(track.to_string_lossy().parse()?);
    }
    if selected.is_empty() {
        selected = (0..reader.tracks().len()).collect();
    }

    let output = Path::new(output);
    let is_mov = output
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mov"));
    let format = if is_mov { Format::Mov } else { Format::Mp4 };
    // Never replaces a file, which could be the one to copy from.
    let mut writer = Writer::new(File::create_new(output)?, format)?;
    writer.copy(&mut reader, &selected)?;
    writer.finish()?;
    Ok(())
}
