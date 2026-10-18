//! M5's audio gate for our own programs: audiotest plays a tone through the audio DMA at 32 kHz,
//! then at 48 kHz, and checks the AIDINTs against the time. Its sound is hashed (xxh3 of the 48 kHz
//! PCM, `pcm_hash`) over its first 200 fields: listened to and approved on 2026-10-18 at b0b30c1.

use mango_core::tty;
use mango_test::{pcm_hash, repo_root, run_field};

#[test]
fn audiotest_plays_at_both_rates() {
    let mut gc = mango_test::boot(&repo_root().join("tests/roms/bin/audiotest.iso")).unwrap();
    let mut sound = Vec::new();
    // From field 0, as mango-test --wav hashes it (the boot's own time is not part of it).
    gc.drain_audio(&mut Vec::new());
    let start = gc.cpu.cycles / mango_core::audio::CYCLES_PER_FRAME;
    for _ in 0..200 {
        run_field(&mut gc, &[]).unwrap();
        gc.drain_audio(&mut sound);
    }
    let text = gc.tty();
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    // As long as the emulated time, to a frame or two (the upsampler runs two inputs late).
    let want = gc.cpu.cycles / mango_core::audio::CYCLES_PER_FRAME - start;
    assert!(want - sound.len() as u64 <= 3, "{} frames for {want}", sound.len());
    // Both tones are there: the left channel's peak, and its sign changes over half a second
    // (0.9-1.4 s is the 32 kHz part, after the counter checks, the last 0.5 s the 48 kHz part).
    let (first, second) = (&sound[43_200..67_200], &sound[sound.len() - 24_000..]);
    for (part, hz) in [(first, 500), (second, 750)] {
        let peak = part.iter().map(|f| f[0].unsigned_abs()).max().unwrap();
        assert!((11_500..=12_500).contains(&peak), "{hz} Hz: peak {peak}");
        let crossings = part.windows(2).filter(|w| (w[0][0] < 0) != (w[1][0] < 0)).count();
        assert!(crossings.abs_diff(hz) <= 4, "{hz} Hz: {crossings} sign changes in half a second");
        assert!(part.iter().all(|f| (f[1] as i32 + f[0] as i32 / 2).abs() <= 2), "{hz} Hz: right = -left / 2");
    }
    assert_eq!(format!("{:016x}", pcm_hash(&sound)), "e73553332b3c5429", "{} frames", sound.len());
}
