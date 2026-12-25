//! The list of samples of a track, stored in less than half of the memory that
//! a `Vec<Sample>` takes up.

use crate::Sample;

/// The most samples in a block, as many as there are bits in `Block::keys`.
const BLOCK_SAMPLES: usize = u64::BITS as usize;

#[derive(Debug, Clone, Default)]
pub(crate) struct Samples {
    blocks: Vec<Block>,
    entries: Vec<Entry>,
    /// Decoding time after the last sample.
    end: i64,
}

/// Samples that follow each other without a gap in their decoding times.
#[derive(Debug, Clone)]
struct Block {
    /// Index of the first sample.
    first: u32,
    description: u32,
    /// Offset and decoding time of the first sample.
    offset: u64,
    decode_time: i64,
    /// Has a bit for each key sample. The lowest is for the first one.
    keys: u64,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    /// Added to the offset of the block.
    offset: u32,
    size: u32,
    duration: u32,
    /// From decoding to presentation.
    time_offset: i32,
}

impl Block {
    fn sample(&self, index: usize, entry: Entry, decode_time: i64) -> Sample {
        Sample {
            offset: self.offset + u64::from(entry.offset),
            size: entry.size,
            time: decode_time.saturating_add(entry.time_offset.into()),
            decode_time,
            duration: entry.duration,
            is_key: self.keys >> (index - self.first as usize) & 1 != 0,
            description: self.description,
        }
    }
}

impl Samples {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Adds a sample. Its time of presentation is `time_offset` after that of
    /// decoding, whatever `sample.time` is.
    pub fn push(&mut self, sample: Sample, time_offset: i32) {
        let index = self.entries.len();
        let offset_in = |block: &Block| {
            let fits = index - (block.first as usize) < BLOCK_SAMPLES
                && self.end == sample.decode_time
                && block.description == sample.description;
            let offset = sample.offset.checked_sub(block.offset)?;
            u32::try_from(offset).ok().filter(|_| fits)
        };
        let offset = self.blocks.last().and_then(offset_in);
        if offset.is_none() {
            self.blocks.push(Block {
                first: index as u32,
                description: sample.description,
                offset: sample.offset,
                decode_time: sample.decode_time,
                keys: 0,
            });
        }
        if let Some(block) = self.blocks.last_mut().filter(|_| sample.is_key) {
            block.keys |= 1 << (index - block.first as usize);
        }
        self.entries.push(Entry {
            offset: offset.unwrap_or(0),
            size: sample.size,
            duration: sample.duration,
            time_offset,
        });
        self.end = sample.decode_time.saturating_add(sample.duration.into());
    }

    /// The size of the last sample, if one with this offset, decoding time and
    /// description would directly follow it.
    pub fn size_before(&self, offset: u64, decode_time: i64, description: u32) -> Option<u32> {
        let (block, last) = (self.blocks.last()?, self.entries.last()?);
        let end = block.offset + u64::from(last.offset);
        let follows = end.checked_add(last.size.into()) == Some(offset)
            && self.end == decode_time
            && block.description == description;
        follows.then_some(last.size)
    }

    /// Makes the last sample larger and longer.
    pub fn extend_last(&mut self, size: u32, duration: u32) {
        if let Some(last) = self.entries.last_mut() {
            let before = last.duration;
            last.size += size;
            last.duration = before.saturating_add(duration);
            let added = last.duration - before;
            self.end = self.end.saturating_add(added.into());
        }
    }

    /// Presentation time after the last sample.
    pub fn end_time(&self) -> i64 {
        let offset = self.entries.last().map_or(0, |last| last.time_offset);
        self.end.saturating_add(offset.into())
    }

    /// Gives back the memory that was kept for more samples.
    pub fn shrink(&mut self) {
        self.blocks.shrink_to_fit();
        self.entries.shrink_to_fit();
    }

    pub fn get(&self, index: usize) -> Option<Sample> {
        let entry = *self.entries.get(index)?;
        let next = self.blocks.partition_point(|b| b.first as usize <= index);
        let block = &self.blocks[next - 1];
        let before = &self.entries[block.first as usize..index];
        let time: i64 = before.iter().map(|entry| i64::from(entry.duration)).sum();
        Some(block.sample(index, entry, block.decode_time.saturating_add(time)))
    }

    pub fn iter(&self) -> Iter<'_> {
        Iter {
            samples: self,
            start: 0,
            end: self.len(),
            next_block: 0,
            decode_time: 0,
        }
    }

    /// The number of samples at the start whose decoding time is wanted. The
    /// samples have to be in the order of these times.
    pub fn partition_point(&self, is_wanted: impl Fn(i64) -> bool) -> usize {
        let next = self.blocks.partition_point(|b| is_wanted(b.decode_time));
        let Some(block) = next.checked_sub(1).map(|index| &self.blocks[index]) else {
            return 0;
        };
        let mut time = block.decode_time;
        let entries = &self.entries[block.first as usize..self.block_end(next - 1)];
        let wanted = entries.iter().take_while(|entry| {
            let is_wanted = is_wanted(time);
            time = time.saturating_add(entry.duration.into());
            is_wanted
        });
        block.first as usize + wanted.count()
    }

    /// The key samples before an index, from the last to the first.
    pub fn keys_before(&self, end: usize) -> impl Iterator<Item = (usize, Sample)> {
        let blocks = self.blocks.partition_point(|b| (b.first as usize) < end);
        let blocks = self.blocks[..blocks].iter().rev();
        let blocks = blocks.filter(|block| block.keys != 0);
        let indexes = blocks.flat_map(move |block| {
            let first = block.first as usize;
            let bits = (0..BLOCK_SAMPLES).rev();
            let keys = bits.filter(move |bit| block.keys >> bit & 1 != 0);
            keys.map(move |bit| first + bit)
        });
        let indexes = indexes.filter(move |&index| index < end);
        indexes.filter_map(|index| Some((index, self.get(index)?)))
    }

    /// Index of the first key sample.
    pub fn first_key(&self) -> Option<usize> {
        let block = self.blocks.iter().find(|block| block.keys != 0)?;
        Some(block.first as usize + block.keys.trailing_zeros() as usize)
    }

    /// Index after the last sample of a block.
    fn block_end(&self, block: usize) -> usize {
        let next = self.blocks.get(block + 1);
        next.map_or(self.len(), |next| next.first as usize)
    }
}

pub(crate) struct Iter<'a> {
    samples: &'a Samples,
    start: usize,
    end: usize,
    /// Index of the first block that starts at `start` or later.
    next_block: usize,
    /// That of the sample at `start`, unless a block starts there.
    decode_time: i64,
}

impl Iterator for Iter<'_> {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        if self.start >= self.end {
            return None;
        }
        let index = self.start;
        let blocks = &self.samples.blocks;
        if let Some(block) = blocks.get(self.next_block) {
            if block.first as usize == index {
                self.decode_time = block.decode_time;
                self.next_block += 1;
            }
        }
        let entry = self.samples.entries[index];
        let sample = blocks[self.next_block - 1].sample(index, entry, self.decode_time);
        self.decode_time = self.decode_time.saturating_add(entry.duration.into());
        self.start += 1;
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end - self.start;
        (left, Some(left))
    }

    /// Goes there directly. This is what `skip` and `step_by` use.
    fn nth(&mut self, count: usize) -> Option<Sample> {
        self.start = self.start.saturating_add(count).min(self.end);
        if self.start == self.end {
            return None;
        }
        let sample = self.samples.get(self.start)?;
        self.start += 1;
        self.decode_time = sample.decode_time.saturating_add(sample.duration.into());
        let blocks = &self.samples.blocks;
        self.next_block = blocks.partition_point(|b| (b.first as usize) < self.start);
        Some(sample)
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<Sample> {
        if self.start >= self.end {
            return None;
        }
        self.end -= 1;
        self.samples.get(self.end)
    }
}

impl ExactSizeIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples with gaps in time, jumps in the file, and other descriptions.
    fn examples() -> Vec<(Sample, i32)> {
        let mut state = 1u32;
        let mut random = move |limit: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % limit
        };
        let (mut offset, mut decode_time, mut description) = (1 << 33, -500, 0);
        let sample = |_| {
            match random(100) {
                0 => offset += 5 << 30,
                1 => offset -= 1 << 20,
                2 => decode_time += 77,
                3 => description ^= 1,
                _ => {}
            }
            let time_offset = random(200) as i32 - 100;
            let sample = Sample {
                offset,
                size: random(5000),
                time: decode_time + i64::from(time_offset),
                decode_time,
                duration: random(50),
                is_key: random(40) == 0,
                description,
            };
            offset += u64::from(sample.size);
            decode_time += i64::from(sample.duration);
            (sample, time_offset)
        };
        (0..5000).map(sample).collect()
    }

    #[test]
    fn is_like_a_list() {
        let examples = examples();
        let mut samples = Samples::default();
        for &(sample, time_offset) in &examples {
            samples.push(sample, time_offset);
        }
        let list: Vec<_> = examples.iter().map(|example| example.0).collect();
        assert_eq!(samples.len(), list.len());
        assert!(samples.iter().eq(list.iter().copied()));
        assert!(samples.iter().rev().eq(list.iter().rev().copied()));
        assert!((0..list.len()).all(|index| samples.get(index) == Some(list[index])));
        assert_eq!(samples.get(list.len()), None);
        for step in [2, 63, 64, 65, 1000] {
            let steps = samples.iter().skip(step / 2).step_by(step);
            assert!(steps.eq(list.iter().copied().skip(step / 2).step_by(step)));
        }
        let mut mixed = samples.iter();
        assert_eq!(mixed.nth(100), Some(list[100]));
        assert!(mixed.eq(list[101..].iter().copied()));

        assert_eq!(samples.first_key(), list.iter().position(|s| s.is_key));
        for end in [0, 1, 64, 65, 777, list.len()] {
            let keys = (0..end).rev().filter(|&index| list[index].is_key);
            let keys = keys.map(|index| (index, list[index]));
            assert!(samples.keys_before(end).eq(keys));
        }
        for time in (-600..list[list.len() - 1].decode_time + 100).step_by(7) {
            let expected = list.partition_point(|sample| sample.decode_time <= time);
            assert_eq!(samples.partition_point(|t| t <= time), expected);
        }
    }

    #[test]
    fn last_sample_grows() {
        let mut samples = Samples::default();
        let mut sample = examples()[0].0;
        (sample.size, sample.duration) = (100, 10);
        samples.push(sample, 0);
        let end = (sample.offset + 100, sample.decode_time + 10);
        assert_eq!(samples.size_before(end.0, end.1, 0), Some(100));
        assert_eq!(samples.size_before(end.0 + 1, end.1, 0), None);
        assert_eq!(samples.size_before(end.0, end.1 + 1, 0), None);
        assert_eq!(samples.size_before(end.0, end.1, 1), None);
        samples.extend_last(50, 5);
        assert_eq!(samples.size_before(end.0 + 50, end.1 + 5, 0), Some(150));
        assert_eq!(samples.iter().next(), samples.get(0));
        assert_eq!(
            samples.get(0).map(|s| (s.size, s.duration)),
            Some((150, 15))
        );
    }
}
