//! Reads and copies many damaged files. Run it with overflow checks:
//!
//! ```sh
//! cargo test --profile fuzz --test fuzz -- --ignored --nocapture
//! ```
//!
//! `MP4_TRACER_FUZZ_SECONDS` changes how long it takes. A panic comes with the
//! seed of the file.

mod common;

use std::time::{Duration, Instant};

use common::{CLIPS, Random, clip, clip_with_edits, copy, open, read_all};
use mp4_tracer::Format;

#[test]
#[ignore = "takes a minute"]
fn damaged_files() {
    let seconds = std::env::var("MP4_TRACER_FUZZ_SECONDS").ok();
    let seconds = seconds.and_then(|s| s.parse().ok()).unwrap_or(60);
    let start = Instant::now();
    let mut clips = CLIPS.map(clip).to_vec();
    clips.push(clip_with_edits());
    let mut longest = Duration::ZERO;
    let mut seed = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        seed += 1;
        let result = std::panic::catch_unwind(|| {
            let mut random = Random(u64::wrapping_mul(seed, 0x9e37_79b9_7f4a_7c15) | 1);
            let mut data = clips[random.below(clips.len())].clone();
            random.damage(&mut data);
            let start = Instant::now();
            read_all(&data);
            let format = [Format::Mp4, Format::Mov][random.below(2)];
            if let Ok(copied) = copy(&data, format) {
                assert!(open(&copied).is_ok());
            }
            start.elapsed()
        });
        longest = longest.max(result.unwrap_or_else(|_| panic!("seed {seed}")));
    }
    println!("{seed} files, the slowest took {longest:?}");
}
