//! `stbl`: the sample table of a file without fragments.

use crate::boxes::{Fields, find, need};
use crate::track::{Budget, Run, Track};
use crate::{Error, Result};

pub(crate) struct SampleTable<'a> {
    sizes: SampleSizes<'a>,
    durations: Runs<'a>,
    time_offsets: Runs<'a>,
    /// The rest of the numbers of key samples. Without the box, all are.
    keys: Option<Fields<'a>>,
    chunks: Chunks<'a>,
}

impl<'a> SampleTable<'a> {
    pub fn new(table: Fields<'a>) -> Result<SampleTable<'a>> {
        let keys = match find(table, &[b"stss"]) {
            Some(mut stss) => {
                stss.version()?;
                stss.u32()?;
                Some(stss)
            }
            None => None,
        };
        Ok(SampleTable {
            sizes: SampleSizes::new(table)?,
            durations: Runs::new(find(table, &[b"stts"])),
            time_offsets: Runs::new(find(table, &[b"ctts"])),
            keys,
            chunks: Chunks::new(table)?,
        })
    }

    /// The size of all samples, if it is the same.
    pub fn constant_size(&self) -> Option<u32> {
        self.sizes.constant
    }
}

/// Adds what the table has, up to where it is damaged.
pub(crate) fn add_table(track: &mut Track, table: SampleTable, budget: &mut Budget) {
    let SampleTable {
        mut sizes,
        mut durations,
        mut time_offsets,
        mut keys,
        chunks,
    } = table;
    let mut next_key = keys.as_mut().and_then(|keys| keys.u32().ok());
    let mut number = 0u32;
    // Files with a wrong duration at the end repeat the one before.
    let mut last_duration = 0;
    let mut duration = |max: u32| {
        let (count, duration) = durations.take(max).unwrap_or((max, last_duration));
        // Such values are negative numbers from broken programs.
        last_duration = u32::try_from(duration as i32).unwrap_or(0);
        (count, last_duration)
    };
    for chunk in chunks {
        let mut offset = chunk.offset;
        let mut left = chunk.count;

        // In uncompressed audio all are alike, and there are many.
        let units = track.units(chunk.description);
        if let (Some(units), Some(size)) = (units, sizes.constant) {
            left = left.min(sizes.left);
            sizes.left -= left;
            let frames = units.frames.max(1);
            // Old files give a size of 1 for samples of any size.
            let is_known = units.bytes > 0 && (size == 1 || frames > 1);
            let size = if is_known { units.bytes } else { size };
            left /= frames;
            while left > 0 {
                let (count, duration) = match frames {
                    1 => duration(left),
                    _ => {
                        let mut total = 0u32;
                        let mut rest = frames;
                        while rest > 0 {
                            let (count, duration) = duration(rest);
                            total = total.saturating_add(duration.saturating_mul(count));
                            rest -= count;
                        }
                        (1, total)
                    }
                };
                let run = Run {
                    offset,
                    count,
                    size,
                    duration,
                    time_offset: 0,
                    is_key: true,
                    description: chunk.description,
                };
                if !track.add(run, budget) {
                    return;
                }
                offset = offset.saturating_add(u64::from(size) * u64::from(count));
                left -= count;
            }
            continue;
        }

        for _ in 0..left {
            let Some(size) = sizes.next() else {
                return;
            };
            number = number.saturating_add(1);
            let is_key = keys.as_mut().is_none_or(|keys| {
                while next_key.is_some_and(|key| key < number) {
                    next_key = keys.u32().ok();
                }
                next_key == Some(number)
            });
            // Negative values are only allowed in version 1, but occur in
            // version 0 too.
            let time_offset = time_offsets.take(1).map_or(0, |(_, value)| value as i32);
            let run = Run {
                offset,
                count: 1,
                size,
                duration: duration(1).1,
                time_offset,
                is_key,
                description: chunk.description,
            };
            if !track.add(run, budget) {
                return;
            }
            offset = offset.saturating_add(size.into());
        }
    }
}

/// Goes through `stts` or `ctts`: pairs of a count and a value.
struct Runs<'a> {
    rest: Fields<'a>,
    count: u32,
    value: u32,
}

impl<'a> Runs<'a> {
    /// Without a box there are no values.
    fn new(table: Option<Fields<'a>>) -> Runs<'a> {
        let rest = table.and_then(|table| table.0.get(8..)).unwrap_or(&[]);
        Runs {
            rest: Fields(rest),
            count: 0,
            value: 0,
        }
    }

    /// Takes up to `max` equal values. Returns how many, which is not 0, and
    /// the value.
    fn take(&mut self, max: u32) -> Option<(u32, u32)> {
        while self.count == 0 {
            self.count = self.rest.u32().ok()?;
            self.value = self.rest.u32().ok()?;
        }
        let count = self.count.min(max);
        self.count -= count;
        Some((count, self.value))
    }
}

/// Goes through `stsz` or `stz2`.
struct SampleSizes<'a> {
    rest: Fields<'a>,
    left: u32,
    /// The size of all samples, if it is the same.
    constant: Option<u32>,
    /// Bits per entry: 4, 8, 16 or 32.
    bits: u8,
    /// The second entry of a byte, with 4 bits.
    half: Option<u32>,
}

impl<'a> SampleSizes<'a> {
    fn new(table: Fields<'a>) -> Result<SampleSizes<'a>> {
        let (mut rest, is_compact) = match find(table, &[b"stsz"]) {
            Some(stsz) => (stsz, false),
            None => (need(table, &[b"stz2"])?, true),
        };
        rest.version()?;
        let field = rest.u32()?;
        let left = rest.u32()?;
        let (constant, bits) = match is_compact {
            true => (None, field as u8),
            false => (Some(field).filter(|&size| size > 0), 32),
        };
        if !matches!(bits, 4 | 8 | 16 | 32) {
            return Err(Error::Invalid("`stz2`"));
        }
        Ok(SampleSizes {
            rest,
            left,
            constant,
            bits,
            half: None,
        })
    }
}

impl Iterator for SampleSizes<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        self.left = self.left.checked_sub(1)?;
        if self.constant.is_some() {
            return self.constant;
        }
        match self.bits {
            4 => match self.half.take() {
                Some(size) => Some(size),
                None => {
                    let byte = u32::from(self.rest.u8().ok()?);
                    self.half = Some(byte & 15);
                    Some(byte >> 4)
                }
            },
            8 => self.rest.u8().ok().map(u32::from),
            16 => self.rest.u16().ok().map(u32::from),
            _ => self.rest.u32().ok(),
        }
    }
}

/// Samples that are next to each other in the file.
struct Chunk {
    offset: u64,
    count: u32,
    description: u32,
}

/// Goes through `stco` or `co64` along with `stsc`.
struct Chunks<'a> {
    offsets: Fields<'a>,
    has_long_offsets: bool,
    left: u32,
    /// Number of the next chunk, from 1.
    number: u32,
    /// First chunk, samples per chunk, and description. Each entry goes up to
    /// the first chunk of the next one.
    runs: Fields<'a>,
    run: [u32; 3],
    next_run: Option<[u32; 3]>,
}

fn chunk_run(runs: &mut Fields) -> Option<[u32; 3]> {
    Some([runs.u32().ok()?, runs.u32().ok()?, runs.u32().ok()?])
}

impl<'a> Chunks<'a> {
    fn new(table: Fields<'a>) -> Result<Chunks<'a>> {
        let (mut offsets, has_long_offsets) = match find(table, &[b"stco"]) {
            Some(stco) => (stco, false),
            None => (need(table, &[b"co64"])?, true),
        };
        offsets.version()?;
        let left = offsets.u32()?;
        let mut runs = need(table, &[b"stsc"])?;
        runs.version()?;
        runs.u32()?;
        let run = chunk_run(&mut runs).ok_or(Error::UnexpectedEnd)?;
        let next_run = chunk_run(&mut runs);
        Ok(Chunks {
            offsets,
            has_long_offsets,
            left,
            number: 1,
            runs,
            run,
            next_run,
        })
    }
}

impl Iterator for Chunks<'_> {
    type Item = Chunk;

    fn next(&mut self) -> Option<Chunk> {
        self.left = self.left.checked_sub(1)?;
        while let Some(run) = self.next_run.filter(|run| run[0] <= self.number) {
            self.run = run;
            self.next_run = chunk_run(&mut self.runs);
        }
        self.number = self.number.saturating_add(1);
        let offset = match self.has_long_offsets {
            true => self.offsets.u64().ok()?,
            false => self.offsets.u32().ok()?.into(),
        };
        let [_, count, description] = self.run;
        Some(Chunk {
            offset,
            count,
            description: description.wrapping_sub(1),
        })
    }
}
