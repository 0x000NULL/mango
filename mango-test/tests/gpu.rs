//! M3's gate: mango-gpu against mango-sw at every pinned checkpoint, at 1x, by PSNR
//! (thresholds set 2026-10-17; COMPAT): our programs at least 40 dB over
//! the whole frame and 30 dB in the worst 32x32 tile, the titles 35 and 25. A miss is
//! investigated, never answered by a lower threshold.
//!
//! Needs a GPU, so it runs only with MANGO_GPU=1 (the Windows runner's dispatch-only job,
//! or by hand); the titles also need MANGO_ROMS. Each check runs mango-sw and mango-gpu side by
//! side in one emulation (`boot_tee`).

use mango_test::{Press, Psnr, boot_tee, frame, frame_hash, gpu_frame, psnr, repo_root, roms_dir, run_field};
use std::path::Path;

const OURS: (f64, f64) = (40.0, 30.0);
const TITLES: (f64, f64) = (35.0, 25.0);

fn gpu() -> bool {
    let on = std::env::var("MANGO_GPU").as_deref() == Ok("1");
    if !on {
        eprintln!("MANGO_GPU is not 1: skipping the GPU gate");
    }
    on
}

/// Runs `path` for `fields` with both renderers; checks mango-sw's frame is still its golden
/// and mango-gpu's meets `(whole, tile)`.
fn check(path: &Path, fields: u32, presses: &[&str], golden: &str, (whole, tile): (f64, f64)) -> Psnr {
    let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
    let mut gc = boot_tee(path).unwrap();
    for _ in 0..fields {
        run_field(&mut gc, &presses).unwrap();
    }
    let sw = frame(&gc);
    assert_eq!(format!("{:016x}", frame_hash(&sw)), golden, "mango-sw's frame moved under the tee");
    let p = psnr(&sw, &gpu_frame(&mut gc)).unwrap();
    println!("{}: {p}", path.display());
    assert!(p.whole >= whole && p.worst_tile >= tile, "{}: {p}; the gate is {whole} / {tile} dB", path.display());
    p
}

#[test]
fn our_programs_meet_the_threshold() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    check(&bin.join("hello.iso"), 30, &[], "084b6ac0f305d218", OURS);
    check(&bin.join("gxtest.iso"), 30, &[], "bcb3f13e590fba3f", OURS);
    check(&bin.join("gxtest2.iso"), 30, &[], "dc9b75207061b34c", OURS);
    // The pixel engine's corners (the programmable path). Before the constant-alpha ordering fix
    // in 23f0713 this measured 31.99 / 22.22 dB, so that regression fails here.
    check(&bin.join("gxtest3.iso"), 30, &[], "f600839b196f2b92", OURS);
}

/// mango-gpu alone, as the frontend runs it: its own EFB-to-texture copies into RAM, and frames
/// from the deferred readback (a field late, never waiting), taken every field. Our programs'
/// pictures are still by field 30, so the last one must meet the gate against mango-sw's.
#[test]
fn gpu_alone_with_deferred_frames() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for name in ["gxtest2.iso", "gxtest3.iso"] {
        let path = bin.join(name);
        let sw = frame(&mango_test::run(&path, 30).unwrap());
        let mut gc = mango_test::boot(&path).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let device = r.device_loss();
        gc.bus.gx.renderer = Box::new(r);
        let mut last = None;
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
            last = Some(gpu_frame(&mut gc));
        }
        // Its fallback would pass this trivially.
        assert_eq!(device.why(), None, "{name}: mango-gpu gave up");
        let p = psnr(&sw, &last.unwrap()).unwrap();
        println!("{name} alone, deferred: {p}");
        assert!(p.whole >= OURS.0 && p.worst_tile >= OURS.1, "{name} alone, deferred: {p}");
    }
}

/// EFB-to-texture copies on the GPU (copy_tex.wgsl, then mango-sw's TexCopy::store) write RAM
/// byte for byte as mango-sw's copy of the same EFB does, for every copy our programs make.
#[test]
fn texture_copies_write_mango_sws_bytes() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for name in ["gxtest2.iso", "gxtest3.iso"] {
        let mut gc = mango_test::boot(&bin.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let check = r.copy_check.clone();
        check.lock().unwrap().enabled = true;
        gc.bus.gx.renderer = Box::new(r);
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
        }
        let c = *check.lock().unwrap();
        println!("{name}: {} texture copies checked", c.checked);
        assert_eq!(c.mismatch, None, "{name}: a texture copy's bytes differ from mango-sw's");
        if name == "gxtest2.iso" {
            assert!(c.checked > 0, "gxtest2 makes a texture copy");
        }
    }
}

/// The same for every texture copy the titles make up to their checkpoints (many formats, the
/// box filter, z copies), with mango-gpu alone.
#[test]
fn title_texture_copies_write_mango_sws_bytes() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    for (name, fields, presses) in [(ww, 1200, vec![]), (melee, 1900, vec!["400:A", "700:A", "1300:START"])] {
        let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
        let mut gc = mango_test::boot(&dir.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let check = r.copy_check.clone();
        check.lock().unwrap().enabled = true;
        gc.bus.gx.renderer = Box::new(r);
        for _ in 0..fields {
            run_field(&mut gc, &presses).unwrap();
        }
        let c = *check.lock().unwrap();
        println!("{name}: {} texture copies checked", c.checked);
        assert_eq!(c.mismatch, None, "{name}: a texture copy's bytes differ from mango-sw's");
    }
}

/// The device-lost path, forced: from the loss on, mango-sw draws, so the pictures are its
/// goldens exactly. gxtest2 loses the device before it draws anything (every draw, copy and BP
/// write then goes to the fallback); hello loses it halfway, while its XFB is on the CPU.
#[test]
fn a_lost_device_falls_back_to_mango_sw() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for (name, lose_at, golden) in [("gxtest2.iso", 0, "dc9b75207061b34c"), ("hello.iso", 15, "084b6ac0f305d218")] {
        let mut gc = mango_test::boot(&bin.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let device = r.device_loss();
        gc.bus.gx.renderer = Box::new(r);
        for f in 0..30 {
            if f == lose_at {
                device.trigger();
            }
            run_field(&mut gc, &[]).unwrap();
            gpu_frame(&mut gc);
        }
        assert!(device.why().is_some(), "{name}: the loss was not seen");
        assert_eq!(format!("{:016x}", frame_hash(&gpu_frame(&mut gc))), golden, "{name} after a lost device");
    }
}

#[test]
fn the_titles_meet_the_threshold() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    check(&dir.join(ww), 1200, &[], "2a97ac2d4269dd82", TITLES);
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    check(&dir.join(melee), 1900, &["400:A", "700:A", "1300:START"], "0a1e3736f7c51258", TITLES);
}

/// A title that loses the device a hundred fields before its checkpoint draws every field, so by
/// then mango-sw (handed the GPU's BP side state) shows the golden exactly.
#[test]
fn a_title_survives_a_lost_device() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    let mut gc = mango_test::boot(&dir.join(ww)).unwrap();
    let r = mango_gpu::GpuRenderer::new().unwrap();
    let device = r.device_loss();
    gc.bus.gx.renderer = Box::new(r);
    for f in 0..1200 {
        if f == 1100 {
            assert_eq!(device.why(), None, "mango-gpu gave up before the forced loss");
            device.trigger();
        }
        run_field(&mut gc, &[]).unwrap();
        gpu_frame(&mut gc);
    }
    assert_eq!(format!("{:016x}", frame_hash(&gpu_frame(&mut gc))), "2a97ac2d4269dd82", "Wind Waker after a lost device");
}
