//! Reading at any position of a file.

use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::{Error, Result};

pub(crate) struct Source<R> {
    reader: BufReader<R>,
    /// Where the reader is, or `None` after a failure.
    position: Option<u64>,
    length: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(reader: R) -> Result<Source<R>> {
        let mut reader = BufReader::new(reader);
        let length = reader.seek(SeekFrom::End(0))?;
        Ok(Source {
            reader,
            position: Some(length),
            length,
        })
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub fn read_at(&mut self, position: u64, data: &mut [u8]) -> Result<()> {
        // Keeps what is in the buffer where possible.
        let difference = |from: u64| i64::try_from(i128::from(position) - i128::from(from)).ok();
        let distance = self.position.and_then(difference);
        self.position = None;
        match distance {
            Some(distance) => self.reader.seek_relative(distance)?,
            None => {
                self.reader.seek(SeekFrom::Start(position))?;
            }
        }
        self.reader.read_exact(data)?;
        self.position = Some(position + data.len() as u64);
        Ok(())
    }

    /// Replaces the contents of `data`. Fails before it takes up memory for
    /// more than there is in the file.
    pub fn read_to(&mut self, position: u64, size: u64, data: &mut Vec<u8>) -> Result<()> {
        data.clear();
        let end = position.checked_add(size);
        if end.is_none_or(|end| end > self.length) {
            return Err(Error::UnexpectedEnd);
        }
        let size = usize::try_from(size).map_err(|_| Error::Unsupported("size over 4 GiB"))?;
        data.resize(size, 0);
        let result = self.read_at(position, data);
        if result.is_err() {
            data.clear();
        }
        result
    }
}
