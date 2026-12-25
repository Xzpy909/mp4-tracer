//! Reads and writes MP4 and MOV files, in safe Rust with no dependencies.
//!
//! [`Reader`] finds the tracks of a file and gives their samples to a decoder.
//! [`Writer`] puts samples from an encoder or from another file into a new one.
//! Neither of them decodes or encodes anything itself.
//!
//! It is written from the public specifications: ISO/IEC 14496-12 (the ISO base
//! media file format), 14496-14 (MP4), 14496-15 (NAL units in it), and Apple's
//! QuickTime File Format.
//!
//! # Example
//!
//! ```no_run
//! use std::fs::File;
//! use mp4_tracer::{Reader, TrackKind};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut reader = Reader::open(File::open("clip.mp4")?)?;
//! let mut tracks = reader.tracks().iter();
//! let video = tracks.position(|track| track.kind() == TrackKind::Video);
//! let video = video.ok_or("no video")?;
//!
//! let description = &reader.tracks()[video].descriptions()[0];
//! println!("{:?}, {:?}", description.codec(), description.config());
//!
//! reader.select(&[video]);
//! while let Some(packet) = reader.next_packet()? {
//!     let time = reader.tracks()[video].nanoseconds(packet.sample.time);
//!     println!("{} bytes to show at {time} ns", packet.data.len());
//! }
//! # Ok(())
//! # }
//! ```

mod boxes;
mod chapters;
mod description;
mod entry;
mod error;
mod fragment;
mod index;
mod metadata;
mod movie;
mod reader;
mod samples;
mod source;
mod table;
mod text;
mod track;
mod writer;

pub use boxes::FourCc;
pub use chapters::Chapter;
pub use description::{AudioInfo, Codec, PcmFormat, SampleDescription, VideoInfo};
pub use error::{Error, Result};
pub use metadata::{Metadata, Picture, PictureFormat, Tag, TagKind, TagValue};
pub use reader::{Packet, Reader, is_mp4};
pub use track::{Edit, Sample, Track, TrackKind};
pub use writer::{SampleInfo, TrackSettings, Writer};

/// The two kinds of files. They have almost the same structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// MP4, also with another extension such as M4A or M4V.
    Mp4,
    /// QuickTime.
    Mov,
}
