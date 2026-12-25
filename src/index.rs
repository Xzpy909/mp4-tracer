//! Fragmented files that say where their fragments are, in a `sidx` or an `mfra`
//! box: only those that are needed are read.

use std::io::{Read, Seek};
use std::time::Duration;

use crate::boxes::{Fields, boxes};
use crate::fragment::{Defaults, add_fragment};
use crate::reader::{Reader, top_level_box};
use crate::source::Source;
use crate::track::{Budget, Track};
use crate::{Error, Result, TrackKind};

const SECOND: i64 = 1_000_000_000;

/// How far to read ahead for a track that has no more samples, to find out
/// whether there are any. This matters where the sound ends before the pictures.
const MAX_AHEAD: i64 = 10 * SECOND;

/// How far to look back for a track that has nothing at some time.
const MAX_BACK: i64 = 10 * SECOND;

/// The same for subtitles and the like, which can last longer.
const MAX_BACK_TEXT: i64 = 30 * SECOND;

pub(crate) struct Index {
    /// In the order of the file. The first one is the first fragment.
    points: Vec<Point>,
    defaults: Vec<Defaults>,
    budget: Budget,
    /// The point where the samples start that the tracks have now.
    start: usize,
    /// Whether nothing has been read there yet.
    is_new: bool,
    /// Where to look for the next fragment, or `None` after the last one.
    next: Option<u64>,
    /// Where `next_packet` has to go before it goes on.
    pub goal: Option<Goal>,
}

/// A place in the file where fragments can be read from.
#[derive(Clone, Copy)]
struct Point {
    offset: u64,
    /// About when the samples there are presented, in nanoseconds. This only
    /// says where to look first.
    time: i64,
}

#[derive(Clone, Copy)]
pub(crate) enum Goal {
    Start,
    Time(Duration),
}

/// What happened to the next fragment.
#[derive(PartialEq)]
enum Step {
    Added,
    /// There are no more.
    End,
    /// The index is wrong, or the fragment does not say when its samples are and
    /// needs those before it.
    Unusable,
}

impl Index {
    /// Looks for an index of the fragments after `position`, which is the end of
    /// the header.
    pub fn find<R: Read + Seek>(
        source: &mut Source<R>,
        mut position: u64,
        tracks: &[Track],
        defaults: &[Defaults],
    ) -> Result<Option<Index>> {
        /// What comes next if a `sidx` is not for the whole file.
        const MORE: [&[u8; 4]; 4] = [b"moof", b"mdat", b"styp", b"sidx"];

        let mut data = Vec::new();
        let mut points = None;
        // Where a `sidx` may be.
        while let Some((kind, start, end)) = top_level_box(source, position)? {
            if &kind == b"moof" {
                break;
            }
            if &kind == b"sidx" && points.is_none() {
                source.read_to(start, end - start, &mut data)?;
                if let Ok((found, last)) = parse_sidx(Fields(&data), end, tracks) {
                    // There can also be one for each part of the file.
                    let next = top_level_box(source, last)?.map(|next| next.0);
                    let has_more = next.is_some_and(|next| MORE.contains(&&next));
                    points = (!has_more && last <= source.length()).then_some(found);
                }
            }
            position = end;
        }
        let mut points = match points {
            Some(points) => points,
            None => find_mfra(source, tracks, &mut data)?,
        };
        points.retain(|point| (position + 1..source.length()).contains(&point.offset));
        if points.is_empty() {
            return Ok(None);
        }
        points.push(Point {
            offset: position,
            time: i64::MIN,
        });
        points.sort_unstable_by_key(|point| (point.offset, point.time));
        points.dedup_by_key(|point| point.offset);
        points.shrink_to_fit();
        Ok(Some(Index {
            points,
            defaults: defaults.to_vec(),
            budget: Budget::new(source.length()),
            start: 0,
            is_new: true,
            next: Some(position),
            goal: None,
        }))
    }
}

/// Returns where the parts of the file start that a `sidx` box is for, and where
/// the last one ends. `end` is where the box itself does.
fn parse_sidx(mut sidx: Fields, end: u64, tracks: &[Track]) -> Result<(Vec<Point>, u64)> {
    let invalid = Error::Invalid("`sidx`");
    let (version, _) = sidx.version()?;
    let id = sidx.u32()?;
    let timescale = i128::from(sidx.u32()?);
    let mut time = i128::from(sidx.time(version)?);
    let mut offset = end.saturating_add(sidx.time(version)?);
    if timescale == 0 {
        return Err(invalid);
    }
    let track = tracks.iter().find(|track| track.id() == id);
    let shift = track.map_or(0, |track| track.nanoseconds(track.shift));
    sidx.u16()?;
    let mut points = Vec::new();
    for _ in 0..sidx.u16()? {
        let size = sidx.u32()?;
        // Otherwise it is for another `sidx`.
        if size >> 31 != 0 {
            return Err(invalid);
        }
        let nanoseconds = time * i128::from(SECOND) / timescale + i128::from(shift);
        points.push(Point {
            offset,
            time: i64::try_from(nanoseconds).unwrap_or(i64::MAX),
        });
        offset = offset.saturating_add(size.into());
        time += i128::from(sidx.u32()?);
        sidx.u32()?;
    }
    Ok((points, offset))
}

/// Reads the `mfra` box at the end of a file, if there is one.
fn find_mfra<R: Read + Seek>(
    source: &mut Source<R>,
    tracks: &[Track],
    data: &mut Vec<u8>,
) -> Result<Vec<Point>> {
    let mut points = Vec::new();
    let length = source.length();
    let mut mfro = [0; 16];
    let Some(start) = length.checked_sub(16) else {
        return Ok(points);
    };
    source.read_at(start, &mut mfro)?;
    let mut size = Fields(&mfro[12..]);
    let start = length.checked_sub(size.u32()?.into());
    let Some(start) = start.filter(|_| &mfro[4..8] == b"mfro") else {
        return Ok(points);
    };
    if let Some((kind, start, end)) = top_level_box(source, start)? {
        if &kind == b"mfra" {
            source.read_to(start, end - start, data)?;
            for (_, tfra) in boxes(data).filter(|(kind, _)| kind == b"tfra") {
                // What comes before the damage is still of use.
                let _ = parse_tfra(tfra, tracks, &mut points);
            }
        }
    }
    Ok(points)
}

fn parse_tfra(mut tfra: Fields, tracks: &[Track], points: &mut Vec<Point>) -> Result<()> {
    let (version, _) = tfra.version()?;
    let id = tfra.u32()?;
    let track = tracks.iter().find(|track| track.id() == id);
    let track = track.ok_or(Error::Invalid("`tfra`"))?;
    let lengths = tfra.u32()?;
    let rest = [lengths >> 4 & 3, lengths >> 2 & 3, lengths & 3];
    let rest = rest.iter().sum::<u32>() as usize + 3;
    for _ in 0..tfra.u32()? {
        let time = i64::try_from(tfra.time(version)?).unwrap_or(i64::MAX);
        let offset = tfra.time(version)?;
        tfra.take(rest)?;
        points.push(Point {
            offset,
            time: track.nanoseconds(time.saturating_add(track.shift)),
        });
    }
    Ok(())
}

impl<R: Read + Seek> Reader<R> {
    /// Finds out when the tracks end, and reads the first samples.
    pub(crate) fn start_index(&mut self) -> Result<()> {
        let Some(index) = &self.index else {
            return Ok(());
        };
        let last = index.points.len() - 1;
        let enough_time = index.points[last].time.saturating_sub(MAX_BACK_TEXT);
        let mut points = index.points.iter();
        let enough = points.rposition(|point| point.time <= enough_time);
        let enough = enough.unwrap_or(0).min(last);
        let (mut point, mut step) = (last, 1);
        loop {
            self.jump(point);
            loop {
                match self.add_next()? {
                    Step::Added => {}
                    Step::End => break,
                    Step::Unusable => return self.read_all_fragments(),
                }
            }
            let is_missing = |track: &Track| track.sample_count() == 0;
            if point == enough || !self.tracks.iter().any(is_missing) {
                break;
            }
            point = point.saturating_sub(step).max(enough);
            step *= 2;
        }
        let ends = self.tracks.iter().filter(|track| track.sample_count() > 0);
        let end = ends.map(|track| track.nanoseconds(track.next_time())).max();
        for track in &mut self.tracks {
            if track.sample_count() == 0 {
                track.set_end(end.unwrap_or(0));
            }
            track.complete(true);
        }
        // With several parts, it could be necessary to jump at any time.
        if self.tracks.iter().any(|track| track.part_count() > 1) {
            return self.read_all_fragments();
        }
        self.go_to(Goal::Start)
    }

    /// Reads the headers of all fragments.
    ///
    /// This only makes a difference after [`Reader::open_indexed`]: from here on
    /// it is as if the file had been opened with [`Reader::open`]. What
    /// [`Reader::next_packet`] returns next stays the same.
    pub fn read_all_fragments(&mut self) -> Result<()> {
        let Some(index) = &self.index else {
            return Ok(());
        };
        let mut position = index.points[0].offset;
        let mut budget = Budget::new(self.source.length());
        let mut tracks = self.tracks.clone();
        tracks.iter_mut().for_each(Track::clear);
        let mut data = Vec::new();
        while let Some((kind, start, end)) = top_level_box(&mut self.source, position)? {
            if &kind == b"moof" {
                self.source.read_to(start, end - start, &mut data)?;
                let moof = Fields(&data);
                let _ = add_fragment(&mut tracks, moof, position, &index.defaults, &mut budget);
            }
            position = end;
        }
        let goal = index.goal;
        let all = self.tracks.iter().zip(&mut tracks).zip(&mut self.positions);
        for ((old, new), position) in all {
            new.complete(true);
            if let Some(position) = position {
                *position = new.position_like(old, position);
            }
        }
        self.tracks = tracks;
        self.index = None;
        if let Some(goal) = goal {
            self.set_positions(goal);
        }
        Ok(())
    }

    /// Reads the fragments that the next packet needs.
    pub(crate) fn prepare(&mut self) -> Result<()> {
        if let Some(goal) = self.index.as_ref().and_then(|index| index.goal) {
            self.go_to(goal)?;
        }
        while self.index.is_some() && self.needs_next() {
            match self.add_next()? {
                Step::Added => {}
                Step::End => break,
                Step::Unusable => self.read_all_fragments()?,
            }
        }
        Ok(())
    }

    /// Whether the next fragment may have something that is due before what the
    /// tracks already have.
    fn needs_next(&self) -> bool {
        let selected = self.tracks.iter().zip(&self.positions);
        let selected = selected.filter_map(|(track, position)| Some((track, (*position)?)));
        let mut first_due = i64::MAX;
        let mut first_missing = i64::MAX;
        let mut last_end = i64::MIN;
        for (track, mut position) in selected {
            let end = track.nanoseconds(track.next_due());
            last_end = last_end.max(end);
            match track.presented(&mut position) {
                Some(next) => first_due = first_due.min(track.nanoseconds(next.due)),
                None => first_missing = first_missing.min(end),
            }
        }
        match (first_due, first_missing) {
            (_, i64::MAX) => false,
            (i64::MAX, _) => true,
            _ => first_missing <= first_due && last_end <= first_due.saturating_add(MAX_AHEAD),
        }
    }

    /// Makes the tracks have what is necessary to go on somewhere else.
    fn go_to(&mut self, goal: Goal) -> Result<()> {
        let Some(index) = &mut self.index else {
            return Ok(());
        };
        // If this fails, `next_packet` tries it again.
        index.goal = Some(goal);
        let targets = self.tracks.iter().zip(&self.positions);
        let targets = targets.map(|(track, position)| {
            position.as_ref()?;
            Some(track.search_time_at(goal.time_in(track)))
        });
        let targets: Vec<Option<i64>> = targets.collect();
        if !self.is_reached(&targets) || self.missing_time(&targets).is_some() {
            let times = self.tracks.iter().zip(&targets);
            let times = times.filter_map(|(track, target)| Some(track.nanoseconds((*target)?)));
            let time = times.min().unwrap_or(i64::MIN);
            let points = self.index.as_ref().map_or(&[][..], |index| &index.points);
            let mut point = points
                .iter()
                .rposition(|point| point.time <= time)
                .unwrap_or(0);
            let mut step = 1;
            loop {
                self.jump(point);
                while !self.is_reached(&targets) {
                    match self.add_next()? {
                        Step::Added => {}
                        Step::End => break,
                        Step::Unusable => return self.read_all_fragments(),
                    }
                }
                let Some(wanted) = self.missing_time(&targets) else {
                    break;
                };
                // The point was too late, or not at a key sample.
                let earlier = point.saturating_sub(step);
                let points = self.index.as_ref().map_or(&[][..], |index| &index.points);
                let wanted = points[..point]
                    .iter()
                    .rposition(|point| point.time <= wanted);
                point = wanted.unwrap_or(0).max(earlier);
                step *= 2;
            }
        }
        self.set_positions(goal);
        if let Some(index) = &mut self.index {
            index.goal = None;
        }
        Ok(())
    }

    /// Whether the tracks have everything up to the times to go to.
    fn is_reached(&self, targets: &[Option<i64>]) -> bool {
        if self.index.as_ref().is_none_or(|index| index.next.is_none()) {
            return true;
        }
        let mut is_reached = true;
        let mut last_target = i64::MIN;
        let mut last_end = i64::MIN;
        for (track, target) in self.tracks.iter().zip(targets) {
            if let Some(target) = *target {
                is_reached &= track.sample_count() > 0 && track.has_reached(target);
                last_target = last_target.max(track.nanoseconds(target));
                if track.sample_count() > 0 {
                    last_end = last_end.max(track.nanoseconds(track.next_time()));
                }
            }
        }
        is_reached || last_end > last_target.max(0).saturating_add(MAX_AHEAD)
    }

    /// Returns `None` if the tracks have the key samples for the times to go to.
    /// Otherwise this is about from where on their samples are necessary.
    fn missing_time(&self, targets: &[Option<i64>]) -> Option<i64> {
        // From the first fragment on, there is nothing before.
        self.index.as_ref().filter(|index| index.start > 0)?;
        let starts = self.tracks.iter().filter_map(|track| {
            let first = track.sample(0)?;
            Some(track.nanoseconds(first.decode_time))
        });
        let start = starts.min().unwrap_or(i64::MAX);
        let ends = self.tracks.iter();
        let ends = ends.map(|track| track.nanoseconds(track.media_end));
        let end = ends.max().unwrap_or(0);
        let targets = self.tracks.iter().zip(targets);
        let missing = targets.filter_map(|(track, target)| {
            let target = (*target)?;
            if track.sample(0).is_some_and(|first| first.time <= target) {
                // Key samples can be far apart.
                return (!track.has_key_before(target)).then_some(i64::MIN);
            }
            // The track may have nothing for a while, or have ended.
            let back = match track.kind() {
                TrackKind::Video | TrackKind::Audio => MAX_BACK,
                _ => MAX_BACK_TEXT,
            };
            let target = track.nanoseconds(target).min(end);
            let wanted = target.saturating_sub(back);
            (start > wanted || target == i64::MIN).then_some(wanted)
        });
        missing.min()
    }

    fn set_positions(&mut self, goal: Goal) {
        for (track, position) in self.tracks.iter().zip(&mut self.positions) {
            if let Some(position) = position {
                *position = track.position_at(goal.time_in(track));
            }
        }
    }

    /// Forgets all samples, to go on at a point.
    fn jump(&mut self, point: usize) {
        self.tracks.iter_mut().for_each(Track::clear);
        let Some(index) = &mut self.index else {
            return;
        };
        index.start = point;
        index.is_new = true;
        index.next = Some(index.points[point].offset);
        index.budget = Budget::new(self.source.length());
    }

    /// Adds the samples of the next fragment.
    fn add_next(&mut self) -> Result<Step> {
        /// What there can be at a point.
        const STARTS: [&[u8; 4]; 8] = [
            b"moof", b"styp", b"sidx", b"emsg", b"prft", b"uuid", b"free", b"skip",
        ];

        let Some(index) = &mut self.index else {
            return Ok(Step::End);
        };
        while let Some(position) = index.next {
            let next = top_level_box(&mut self.source, position)?;
            if index.is_new && !next.is_some_and(|next| STARTS.contains(&&next.0)) {
                return Ok(Step::Unusable);
            }
            let Some((kind, start, end)) = next else {
                index.next = None;
                break;
            };
            if &kind == b"moof" {
                let mut data = Vec::new();
                self.source.read_to(start, end - start, &mut data)?;
                index.next = Some(end);
                index.is_new = false;
                let (moof, tracks) = (Fields(&data), &mut self.tracks);
                let _ = add_fragment(tracks, moof, position, &index.defaults, &mut index.budget);
                let has_time = |track: &Track| track.is_placed || track.sample_count() == 0;
                return Ok(match self.tracks.iter().all(has_time) {
                    true => Step::Added,
                    false => Step::Unusable,
                });
            }
            index.next = Some(end);
            index.is_new = false;
        }
        Ok(Step::End)
    }
}

impl Goal {
    fn time_in(self, track: &Track) -> i64 {
        match self {
            Goal::Start => i64::MIN,
            Goal::Time(time) => track.units_of(time),
        }
    }
}
