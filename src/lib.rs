//! Reads MP4 and MOV files, in safe Rust with no dependencies.
//!
//! This finds the tracks of a file and gives their samples to a decoder. It does
//! not decode anything itself.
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
mod description;
mod error;
mod fragment;
mod reader;
mod source;
mod table;
mod track;

pub use boxes::FourCc;
pub use description::{AudioInfo, Codec, PcmFormat, SampleDescription, VideoInfo};
pub use error::{Error, Result};
pub use reader::{Packet, Reader, is_mp4};
pub use track::{Edit, Sample, Track, TrackKind};
