//! The structure of the file: boxes with a size, a type and contents. MOV
//! calls them atoms.

use std::fmt;

use crate::{Error, Result};

/// A type made of four characters, such as `avc1`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCc(pub [u8; 4]);

impl fmt::Display for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.escape_ascii())
    }
}

impl fmt::Debug for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "'{self}'")
    }
}

/// Adds a box to the end of `out`, with the contents that `fill` adds. They have
/// to be shorter than 4 GiB.
pub(crate) fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], fill: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    fill(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// Adds numbers with 32 bits.
pub(crate) fn put_u32s(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|value| value.to_be_bytes()));
}

/// Takes big-endian numbers from the start of some data.
#[derive(Clone, Copy)]
pub(crate) struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    pub fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (taken, rest) = self.0.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(*taken)
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.array().map(u8::from_be_bytes)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_be_bytes)
    }

    pub fn i32(&mut self) -> Result<i32> {
        self.array().map(i32::from_be_bytes)
    }

    /// The version and the flags of a "full" box.
    pub fn version(&mut self) -> Result<(u8, u32)> {
        let value = self.u32()?;
        Ok(((value >> 24) as u8, value & 0xff_ffff))
    }

    /// A time that has 64 bits in version 1 of a box.
    pub fn time(&mut self, version: u8) -> Result<u64> {
        match version {
            1 => self.u64(),
            _ => self.u32().map(u64::from),
        }
    }
}

/// Iterates over the boxes in the contents of another one. One that is too
/// long ends where its parent does, so that a file that was cut off still
/// gives what it has.
pub(crate) fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], Fields<'_>)> {
    let mut rest = Fields(data);
    std::iter::from_fn(move || {
        let whole = rest.0.len();
        let size = rest.u32().ok()?;
        let kind = rest.array().ok()?;
        let size = match size {
            0 => whole,
            1 => usize::try_from(rest.u64().ok()?).unwrap_or(usize::MAX),
            size => size as usize,
        };
        let header = whole - rest.0.len();
        let size = size.checked_sub(header)?.min(rest.0.len());
        let contents = rest.take(size).ok()?;
        Some((kind, Fields(contents)))
    })
}

/// Finds a box inside others, given the types on the way there.
pub(crate) fn find<'a>(data: Fields<'a>, path: &[&[u8; 4]]) -> Option<Fields<'a>> {
    path.iter().try_fold(data, |data, wanted| {
        let mut boxes = boxes(data.0);
        boxes.find(|(kind, _)| kind == *wanted).map(|b| b.1)
    })
}

/// Like [`find`], where a file without the box is invalid.
pub(crate) fn need<'a>(data: Fields<'a>, path: &[&[u8; 4]]) -> Result<Fields<'a>> {
    find(data, path).ok_or(Error::Invalid("a necessary box is missing"))
}
