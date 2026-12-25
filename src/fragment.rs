//! `moof`: the samples of a fragmented file.

use crate::boxes::{Fields, boxes, find, need};
use crate::track::{Budget, Run, Track};
use crate::{Error, Result};

/// `trex`: what the samples in fragments are like unless they say otherwise.
#[derive(Clone, Copy)]
pub(crate) struct Defaults {
    track: u32,
    /// From 1.
    description: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

impl Defaults {
    /// Those of all tracks in a `moov` box.
    pub fn find(moov: Fields) -> Vec<Defaults> {
        let mvex = find(moov, &[b"mvex"]).unwrap_or(Fields(&[]));
        let all = boxes(mvex.0).filter(|(kind, _)| kind == b"trex");
        all.filter_map(|(_, trex)| Defaults::parse(trex).ok())
            .collect()
    }

    fn parse(mut trex: Fields) -> Result<Defaults> {
        trex.version()?;
        Ok(Defaults {
            track: trex.u32()?,
            description: trex.u32()?,
            duration: trex.u32()?,
            size: trex.u32()?,
            flags: trex.u32()?,
        })
    }
}

/// Adds the samples of a `moof` box, which starts at `position`, up to where it
/// is damaged.
pub(crate) fn add_fragment(
    tracks: &mut [Track],
    moof: Fields,
    position: u64,
    all_defaults: &[Defaults],
    budget: &mut Budget,
) -> Result<()> {
    // Where data goes on that does not say where it is.
    let mut data_end = position;
    for (_, traf) in boxes(moof.0).filter(|(kind, _)| kind == b"traf") {
        let mut tfhd = need(traf, &[b"tfhd"])?;
        let (_, flags) = tfhd.version()?;
        let id = tfhd.u32()?;
        let base = match flags & 1 != 0 {
            true => tfhd.u64()?,
            // `default-base-is-moof`.
            false if flags & 0x2_0000 != 0 => position,
            false => data_end,
        };
        let defaults = all_defaults.iter().find(|defaults| defaults.track == id);
        let defaults = defaults.copied().unwrap_or(Defaults {
            track: id,
            description: 1,
            duration: 0,
            size: 0,
            flags: 0,
        });
        let mut field = |flag: u32, default: u32| match flags & flag != 0 {
            true => tfhd.u32(),
            false => Ok(default),
        };
        let defaults = Defaults {
            track: id,
            description: field(2, defaults.description)?,
            duration: field(8, defaults.duration)?,
            size: field(0x10, defaults.size)?,
            flags: field(0x20, defaults.flags)?,
        };
        let mut track = tracks.iter_mut().find(|track| track.id() == id);
        if let (Some(track), Some(mut tfdt)) = (&mut track, find(traf, &[b"tfdt"])) {
            let (version, _) = tfdt.version()?;
            let start = i64::try_from(tfdt.time(version)?);
            track.end = start.map_err(|_| Error::Invalid("start of a fragment"))?;
            track.is_placed = true;
        }
        data_end = base;
        for (_, trun) in boxes(traf.0).filter(|(kind, _)| kind == b"trun") {
            let track = track.as_deref_mut();
            add_run(track, trun, base, &mut data_end, defaults, budget)?;
        }
    }
    Ok(())
}

/// Reads a `trun` box. Without a track, this only finds where the data ends.
fn add_run(
    mut track: Option<&mut Track>,
    mut trun: Fields,
    base: u64,
    data_end: &mut u64,
    defaults: Defaults,
    budget: &mut Budget,
) -> Result<()> {
    const IS_NON_SYNC_SAMPLE: u32 = 0x1_0000;

    let (_, flags) = trun.version()?;
    let mut left = trun.u32()?;
    if flags & 1 != 0 {
        *data_end = base.saturating_add_signed(trun.i32()?.into());
    }
    let mut first_flags = match flags & 4 != 0 {
        true => Some(trun.u32()?),
        false => None,
    };
    let are_alike = flags & 0xf00 == 0;
    while left > 0 {
        let mut field = |flag: u32, default: u32| match flags & flag != 0 {
            true => trun.u32(),
            false => Ok(default),
        };
        let duration = field(0x100, defaults.duration)?;
        let size = field(0x200, defaults.size)?;
        let own_flags = field(0x400, defaults.flags)?;
        let time_offset = field(0x800, 0)? as i32;
        let count = match are_alike && first_flags.is_none() {
            true => left,
            false => 1,
        };
        let run = Run {
            offset: *data_end,
            count,
            size,
            duration,
            time_offset,
            is_key: first_flags.take().unwrap_or(own_flags) & IS_NON_SYNC_SAMPLE == 0,
            description: defaults.description.wrapping_sub(1),
        };
        if let Some(track) = &mut track {
            if !track.add(run, budget) {
                return Err(Error::Invalid("number of samples"));
            }
        }
        *data_end = data_end.saturating_add(u64::from(size) * u64::from(count));
        left -= count;
    }
    Ok(())
}
