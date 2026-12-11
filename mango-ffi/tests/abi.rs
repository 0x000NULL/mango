//! mango-ffi through its C ABI, on our own programs (tests/roms/bin), as an app drives it: discs
//! through `FbFile` callbacks, states through the buffers, the renderer through v1.7's calls.
//! mango-sw always; a GPU when MANGO_GPU=1 (`gpu_suspend_makes_no_gpu_call`).

use std::ffi::c_void;
use std::path::PathBuf;

use mango_ffi::*;

fn program(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/roms/bin").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// An image the app holds, read through the callback: `fail_from` makes every read at or past
/// that offset an I/O error.
struct Image {
    bytes: Vec<u8>,
    fail_from: u64,
}

unsafe extern "C" fn read_image(ctx: *mut c_void, offset: u64, buf: *mut u8, len: usize) -> i64 {
    let img = unsafe { &*(ctx as *const Image) };
    if offset + len as u64 > img.fail_from {
        return -1;
    }
    let from = (offset as usize).min(img.bytes.len());
    let n = len.min(img.bytes.len() - from);
    unsafe { std::ptr::copy_nonoverlapping(img.bytes[from..].as_ptr(), buf, n) };
    n as i64
}

fn file(img: &Image) -> FbFile {
    FbFile { name: c"disc.iso".as_ptr(), size: img.bytes.len() as u64, ctx: img as *const Image as *mut c_void, read: Some(read_image) }
}

fn image(name: &str) -> Box<Image> {
    Box::new(Image { bytes: program(name), fail_from: u64::MAX })
}

fn create(img: &Image) -> *mut FbCore {
    let mut st = FbStatus::ErrPanic;
    let core = unsafe { fb_mango_create_disc(&file(img), 1, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    assert!(!core.is_null());
    core
}

fn run(core: *mut FbCore, fields: u32) {
    for _ in 0..fields {
        assert_eq!(unsafe { fb_mango_run_frame(core) }, FbStatus::Ok);
    }
}

fn picture(core: *mut FbCore) -> (u32, u32, Vec<u8>) {
    let (mut w, mut h) = (0, 0);
    unsafe { fb_mango_frame_size(core, &mut w, &mut h) };
    let p = unsafe { fb_mango_framebuffer(core) };
    assert!(!p.is_null());
    (w, h, unsafe { std::slice::from_raw_parts(p, (w * h * 4) as usize) }.to_vec())
}

fn save(core: *mut FbCore) -> Vec<u8> {
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
    assert_eq!(unsafe { fb_mango_state_save(core, &mut ptr, &mut len) }, FbStatus::Ok);
    let v = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { fb_mango_buffer_free(ptr, len) };
    v
}

fn status(core: *mut FbCore) -> FbMangoRendererStatus {
    let mut s = FbMangoRendererStatus::default();
    assert_eq!(unsafe { fb_mango_renderer_status(core, &mut s) }, FbStatus::Ok);
    s
}

fn note(core: *mut FbCore) -> String {
    let mut buf = [0u8; 512];
    let n = unsafe { fb_mango_renderer_note(core, buf.as_mut_ptr().cast(), buf.len()) };
    String::from_utf8_lossy(&buf[..n.min(511)]).into_owned()
}

/// A state split at its last section, RNDR (the renderer's part): the machine before it, and the
/// renderer's state parsed.
fn split(state: &[u8]) -> (&[u8], mango_core::gx::rstate::RendererState) {
    let at = (0..state.len().saturating_sub(8))
        .rev()
        .find(|&i| {
            &state[i..i + 4] == b"RNDR" && u32::from_le_bytes(state[i + 4..i + 8].try_into().unwrap()) as usize == state.len() - i - 8
        })
        .expect("a RNDR section ends the state");
    let r = mango_core::gx::rstate::RendererState::from_bytes(&state[at + 8..], 640, 528).expect("the renderer's state parses");
    (&state[..at], r)
}

fn software(core: *mut FbCore) {
    assert_eq!(unsafe { fb_mango_set_renderer(core, FB_MANGO_RENDERER_SOFTWARE) }, FbStatus::Ok);
}

fn text(f: impl Fn(*mut std::ffi::c_char, usize) -> usize) -> String {
    let mut buf = [0u8; 128];
    let n = f(buf.as_mut_ptr().cast(), buf.len());
    assert_eq!(f(std::ptr::null_mut(), 0), n, "snprintf style: the full length whatever the cap");
    String::from_utf8(buf[..n].to_vec()).unwrap()
}

/// The pad as the machine polls it (SI's reply, as the game sees it).
fn pad(core: *mut FbCore, port: usize) -> Option<mango_core::si::Pad> {
    mango_ffi::machine(unsafe { &*core }).bus.si.pads[port]
}

/// The apps' golden (docs/ffi-v1.7.md): hello.iso through create_disc, 60 fields with no input on
/// mango-sw, FNV-1a 64 of the 640 x 480 RGBA frame.
const HELLO_GOLDEN: u64 = 0x59a8_bafe_d9e8_db25;

#[test]
fn hello_golden_on_mango_sw() {
    let iso = image("hello.iso");
    let ciso = Box::new(Image { bytes: mango_core::disc::build::build_ciso(&iso.bytes, 0x8000), fail_from: u64::MAX });
    for img in [&iso, &ciso] {
        let core = create(img);
        software(core);
        run(core, 60);
        let (w, h, rgba) = picture(core);
        let got = fnv1a(&rgba);
        assert_eq!((w, h, got), (640, 480, HELLO_GOLDEN), "hello.iso @60: {w}x{h}, FNV-1a 64 {got:016x}");
        assert_eq!(text(|p, n| unsafe { fb_mango_game_id(core, p, n) }), "mnge01");
        assert_eq!(text(|p, n| unsafe { fb_mango_disc_id(core, p, n) }), "mnge01-0-00");
        unsafe { fb_mango_destroy(core) };
    }
}

#[test]
fn versions() {
    assert_eq!((fb_mango_abi_version(), fb_mango_abi_minor()), (1, 7));
    let v = unsafe { std::ffi::CStr::from_ptr(fb_mango_version()) };
    assert_eq!(v.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn null_and_bad_arguments() {
    let mut st = FbStatus::Ok;
    assert!(unsafe { fb_mango_create_disc(std::ptr::null(), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrArg);
    assert!(unsafe { fb_mango_create(std::ptr::null(), 0, std::ptr::null(), 0, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrArg);
    let null = std::ptr::null_mut();
    assert_eq!(unsafe { fb_mango_run_frame(null) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_suspend(null) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_set_renderer(null, 0) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_renderer_status(null, &mut FbMangoRendererStatus::default()) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_state_load(null, [0u8].as_ptr(), 1) }, FbStatus::ErrArg);
    assert!(unsafe { fb_mango_framebuffer(null) }.is_null());
    assert_eq!(unsafe { fb_mango_info(null) }, FbInfo::default());
    unsafe { fb_mango_destroy(null) };

    let img = image("hello.iso");
    let core = create(&img);
    assert_eq!(unsafe { fb_mango_set_renderer(core, 5) }, FbStatus::ErrArg, "an unknown renderer");
    assert_eq!(unsafe { fb_mango_renderer_status(core, std::ptr::null_mut()) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_state_save(core, std::ptr::null_mut(), std::ptr::null_mut()) }, FbStatus::ErrArg);
    unsafe { fb_mango_destroy(core) };
}

#[test]
fn images_that_do_not_boot() {
    let mut st = FbStatus::Ok;
    let junk = Image { bytes: vec![0x5A; 64 << 10], fail_from: u64::MAX };
    assert!(unsafe { fb_mango_create_disc(&file(&junk), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrRom, "no DVD magic word");

    let mut unreadable = image("hello.iso");
    unreadable.fail_from = 0x2440;
    assert!(unsafe { fb_mango_create_disc(&file(&unreadable), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrIo, "the apploader cannot be read");

    let dol = program("hello.dol");
    assert!(unsafe { fb_mango_create(junk.bytes.as_ptr(), junk.bytes.len(), std::ptr::null(), 0, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrRom);
    let core = unsafe { fb_mango_create(dol.as_ptr(), dol.len(), std::ptr::null(), 0, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    unsafe { fb_mango_destroy(core) };
}

#[test]
fn a_disc_runs_on_mango_sw() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    let info = unsafe { fb_mango_info(core) };
    assert_eq!((info.width, info.height, info.sample_rate, info.ports), (640, 480, 48_000, 4));
    let fps = info.fps_num as f64 / info.fps_den as f64;
    assert!((fps - 59.94).abs() < 0.01, "NTSC's field rate: {}/{} = {fps}", info.fps_num, info.fps_den);
    let d = unsafe { fb_mango_display(core) };
    assert_eq!((d.base_width, d.base_height, d.max_width, d.max_height), (640, 480, 2560, 2304));
    assert_eq!(d.flags, FB_DISPLAY_VARIABLE_SIZE | FB_DISPLAY_ASPECT_4_3);

    software(core);
    run(core, 30);
    let s = status(core);
    assert_eq!((s.asked, s.active, s.fell_back, s.scale, s.max_scale), (FB_MANGO_RENDERER_SOFTWARE, FB_MANGO_RENDERER_SOFTWARE, 0, 1, 1));
    let (w, h, rgba) = picture(core);
    assert_eq!((w, h), (640, 480));
    assert!(rgba.chunks(4).all(|p| p[3] == 255));
    assert!(rgba.chunks(4).any(|p| p[..3] != rgba[..3]), "gxtest3 draws something");
    let mut audio = vec![0i16; 2 * 48_000];
    let n = unsafe { fb_mango_audio_read(core, audio.as_mut_ptr(), 48_000) };
    assert_eq!(n, AUDIO_CAP, "30 fields' sound, of which the last 200 ms are kept");
    unsafe { fb_mango_destroy(core) };
}

/// A state saved and loaded through the ABI gives the same machine and pictures; another
/// program's state or garbage is FB_ERR_STATE and changes nothing; suspend on mango-sw does
/// nothing.
#[test]
fn states_round_trip_on_mango_sw() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    software(core);
    run(core, 20);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok, "idempotent");
    let at20 = save(core);
    run(core, 10);
    let want = picture(core);
    let at30 = save(core);

    assert_eq!(unsafe { fb_mango_state_load(core, at20.as_ptr(), at20.len()) }, FbStatus::Ok);
    assert_eq!(save(core), at20, "a save right after a load gives the loaded state back");
    run(core, 10);
    assert_eq!(picture(core), want);
    assert_eq!(save(core), at30);

    let garbage = vec![0xA5u8; 4096];
    assert_eq!(unsafe { fb_mango_state_load(core, garbage.as_ptr(), garbage.len()) }, FbStatus::ErrState);
    // Our discs share one game code; a DOL's state is another game's (no disc, zero ID).
    let dol = program("gxtest3.dol");
    let mut st = FbStatus::ErrPanic;
    let o = unsafe { fb_mango_create(dol.as_ptr(), dol.len(), std::ptr::null(), 0, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    software(o);
    run(o, 5);
    let theirs = save(o);
    unsafe { fb_mango_destroy(o) };
    let ours = save(core);
    assert_eq!(unsafe { fb_mango_state_load(core, theirs.as_ptr(), theirs.len()) }, FbStatus::ErrState);
    assert_eq!(save(core), ours, "a refused load changes nothing");

    assert_eq!(unsafe { fb_mango_reset(core) }, FbStatus::Ok);
    run(core, 30);
    assert_eq!(picture(core), want, "a reset boots the same program afresh");
    unsafe { fb_mango_destroy(core) };
}

/// AUTO with no hardware adapter (the CI runner has none): mango-sw draws, fell_back is 1 and
/// the note says why. With one (MANGO_GPU=1), the GPU draws.
#[test]
fn auto_opens_at_the_first_frame() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    let before = status(core);
    assert_eq!((before.asked, before.active, before.fell_back), (FB_MANGO_RENDERER_AUTO, FB_MANGO_RENDERER_SOFTWARE, 0));
    run(core, 1);
    let s = status(core);
    let n = note(core);
    eprintln!("AUTO: {s:?} {n}");
    if mango_gpu::available() {
        assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE, "{n}");
        assert_eq!(s.fell_back, 0);
    } else {
        assert_eq!((s.active, s.fell_back), (FB_MANGO_RENDERER_SOFTWARE, 1));
        assert!(!n.is_empty(), "the note says why");
    }
    unsafe { fb_mango_destroy(core) };
}

/// v1.7 rule (j) through the ABI: after fb_mango_suspend, saves and loads make no GPU call (the
/// device is destroyed to prove it), and the status stays on the GPU. Then, on a live device, a
/// state loaded while suspended reaches the GPU at the next run_frame: the pictures equal a
/// load in the foreground.
#[test]
fn gpu_suspend_makes_no_gpu_call() {
    if std::env::var("MANGO_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: MANGO_GPU=1 runs it on a GPU");
        return;
    }
    let img = image("gxtest3.iso");

    let core = create(&img);
    run(core, 10);
    let at10 = save(core);
    run(core, 10);
    let at20 = save(core);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    let loss = mango_ffi::device_loss(unsafe { &*core }).expect("a GPU draws");
    loss.trigger();
    assert_eq!(save(core), at20, "suspended: the copy suspend took");
    assert_eq!(unsafe { fb_mango_state_load(core, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    assert_eq!(save(core), at10, "suspended: the loaded state");
    let s = status(core);
    assert_eq!(s.fell_back, 0, "nothing while suspended is a fallback");
    assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE);
    unsafe { fb_mango_destroy(core) };

    let fresh = create(&img);
    run(fresh, 1);
    assert_eq!(unsafe { fb_mango_state_load(fresh, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    run(fresh, 10);
    let want = picture(fresh);
    unsafe { fb_mango_destroy(fresh) };

    let core = create(&img);
    run(core, 25);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_state_load(core, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    run(core, 10);
    assert_eq!(picture(core), want, "the state loaded while suspended, drawn on the GPU");
    let s = status(core);
    assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE, "{}", note(core));
    assert_eq!(s.fell_back, 0);
    unsafe { fb_mango_destroy(core) };
}

/// A state saved on the GPU, loaded on mango-sw and saved again at once: the machine (every
/// section before RNDR) comes back byte for byte, and so does the renderer's part except the XFB
/// pictures the GPU holds itself (mango-sw keeps the XFB in RAM: it has none to save). On the GPU
/// the whole state comes back. android-a6's probe row at d5e8e1e (saveBackIdentical).
#[test]
fn gpu_states_save_back_on_either_renderer() {
    if std::env::var("MANGO_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: MANGO_GPU=1 runs it on a GPU");
        return;
    }
    let img = image("gxtest3.iso");
    let gpu = create(&img);
    run(gpu, 10);
    let on_gpu = save(gpu);
    unsafe { fb_mango_destroy(gpu) };

    let again = create(&img);
    run(again, 1);
    assert_eq!(unsafe { fb_mango_state_load(again, on_gpu.as_ptr(), on_gpu.len()) }, FbStatus::Ok);
    assert_eq!(save(again), on_gpu, "GPU to GPU: the whole state");
    unsafe { fb_mango_destroy(again) };

    let sw = create(&img);
    software(sw);
    run(sw, 1);
    assert_eq!(unsafe { fb_mango_state_load(sw, on_gpu.as_ptr(), on_gpu.len()) }, FbStatus::Ok);
    let back = save(sw);
    let ((machine, mut want), (machine_back, got)) = (split(&on_gpu), split(&back));
    assert!(machine == machine_back, "GPU to mango-sw: the machine byte for byte ({} and {} bytes)", machine.len(), machine_back.len());
    eprintln!("the GPU state's XFB pictures: {}; mango-sw's: {}", want.xfb.len(), got.xfb.len());
    assert!(got.xfb.is_empty());
    want.xfb.clear();
    assert!(want == got, "GPU to mango-sw: the renderer's part but the XFB pictures");
    unsafe { fb_mango_destroy(sw) };
}

/// Rule (d): the buttons by position, the right bumper as Z, and the triggers: the axis alone
/// (travel, no click), the bit alone (full travel and the click), both. Ports 1-3 start out; the
/// host's inputs survive a state load and a reset (rule (g)).
#[test]
fn the_pads_as_the_game_sees_them() {
    use mango_ffi::mask;
    let img = image("hello.iso");
    let core = create(&img);
    software(core);
    assert!(unsafe { fb_mango_pad_analog(core, 0) } && !unsafe { fb_mango_pad_analog(core, 1) });
    assert!(pad(core, 0).is_some() && pad(core, 1).is_none());

    unsafe { fb_mango_set_input(core, 0, mask::B | mask::Y | mask::A | mask::X | mask::START | mask::UP | mask::R | 1 << 9 | 1 << 2) };
    let p = pad(core, 0).unwrap();
    assert_eq!(p.buttons, 0x1F00 | 1 << 3 | 1 << 4, "A B X Y Start, up, Z; L1 and Select ignored");
    assert_eq!((p.stick, p.c_stick, p.triggers), ((128, 128), (128, 128), (0, 0)), "at rest");

    let axes: [i16; 6] = [-32768, 32767, 32767, -32768, 16384, 0];
    unsafe { fb_mango_set_input(core, 0, 0) };
    unsafe { fb_mango_set_axes(core, 0, axes.as_ptr(), 6) };
    let p = pad(core, 0).unwrap();
    assert_eq!((p.stick, p.c_stick), ((0, 0), (255, 255)), "left and down; right and up");
    assert_eq!((p.buttons, p.triggers), (0, (128, 0)), "L's axis alone: travel, no click");
    unsafe { fb_mango_set_input(core, 0, mask::R2) };
    let p = pad(core, 0).unwrap();
    assert_eq!((p.buttons, p.triggers), (1 << 5, (128, 255)), "R's bit alone: full travel and the click");
    unsafe { fb_mango_set_input(core, 0, mask::L2) };
    assert_eq!(pad(core, 0).unwrap().triggers, (255, 0), "both: the click and full travel");
    unsafe { fb_mango_set_axes(core, 0, [100i16, -100].as_ptr(), 2) };
    assert_eq!(pad(core, 0).unwrap().triggers, (255, 0), "missing axes are at rest");
    assert_eq!(pad(core, 0).unwrap().stick, (128, 128));

    unsafe { fb_mango_set_pad(core, 2, FB_PAD_DIGITAL) };
    unsafe { fb_mango_set_input(core, 2, mask::START) };
    run(core, 5);
    let s = save(core);
    unsafe { fb_mango_set_pad(core, 2, FB_PAD_NONE) };
    assert!(pad(core, 2).is_none());
    assert_eq!(unsafe { fb_mango_state_load(core, s.as_ptr(), s.len()) }, FbStatus::Ok);
    assert!(pad(core, 2).is_none(), "a state load keeps the host's plugs");
    unsafe { fb_mango_set_pad(core, 2, FB_PAD_DUALSHOCK) };
    assert_eq!(unsafe { fb_mango_reset(core) }, FbStatus::Ok);
    assert_eq!(pad(core, 2).map(|p| p.buttons), Some(1 << 12), "and a reset");
    let mut out = [9u8; 2];
    unsafe { fb_mango_rumble(core, 0, out.as_mut_ptr()) };
    assert_eq!(out, [0, 0], "hello runs no motor");
    unsafe { fb_mango_set_input(core, 7, mask::START) }; // no such port: nothing
    unsafe { fb_mango_destroy(core) };
}

/// Rule (h): card and SRAM sizes, refusals and dirty flags; a state never carries either.
#[test]
fn cards_and_sram() {
    let img = image("hello.iso");
    let core = create(&img);
    software(core);
    let card = 16usize << 20;
    assert_eq!(
        (unsafe { fb_mango_card_size(core, 0) }, unsafe { fb_mango_card_size(core, 1) }, unsafe { fb_mango_card_size(core, 2) }),
        (card, card, 0)
    );
    assert_eq!(unsafe { fb_mango_sram_size(core) }, 64);

    let mut sram = [0u8; 64];
    assert_eq!(unsafe { fb_mango_sram_read(core, sram.as_mut_ptr(), 64) }, 64);
    assert!(!unsafe { fb_mango_sram_dirty(core) });
    assert_eq!(unsafe { fb_mango_sram_write(core, sram.as_ptr(), 63) }, FbStatus::ErrArg, "a wrong length");
    sram[0x12] ^= 0x40; // a setting the console keeps
    assert_eq!(unsafe { fb_mango_sram_write(core, sram.as_ptr(), 64) }, FbStatus::Ok);

    let mut a = vec![0xFFu8; card];
    a[0x2000] = 7;
    assert_eq!(unsafe { fb_mango_card_write(core, 0, a.as_ptr(), card - 1) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_card_write(core, 2, a.as_ptr(), card) }, FbStatus::ErrArg, "no slot 2");
    assert_eq!(unsafe { fb_mango_card_write(core, 0, a.as_ptr(), card) }, FbStatus::Ok);
    run(core, 3);
    assert_eq!(unsafe { fb_mango_sram_write(core, sram.as_ptr(), 64) }, FbStatus::ErrSave, "the right length after the first frame");
    assert_eq!(unsafe { fb_mango_card_write(core, 1, a.as_ptr(), card) }, FbStatus::Ok, "cards at any time");
    let ex = &mango_ffi::machine(unsafe { &*core }).bus.exi;
    assert_eq!(
        (ex.cards[0].as_ref().map(|c| c.data[0x2000]), ex.cards[1].is_some(), ex.sram[0x12]),
        (Some(7), false, sram[0x12]),
        "A in, B out"
    );

    let s = save(core);
    let mut b = vec![0xFFu8; card];
    b[0x2000] = 9;
    assert_eq!(unsafe { fb_mango_card_write(core, 0, b.as_ptr(), card) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_state_load(core, s.as_ptr(), s.len()) }, FbStatus::Ok);
    let mut got = vec![0u8; card];
    assert_eq!(unsafe { fb_mango_card_read(core, 0, got.as_mut_ptr(), card) }, card);
    assert_eq!(got[0x2000], 9, "a state load never rolls a card back");
    assert!(!unsafe { fb_mango_card_dirty(core, 0) });

    // The game's writes (the core's own card tests drive the EXI; here the image changes).
    {
        let gc = mango_ffi::machine_mut(unsafe { &mut *core });
        gc.bus.exi.cards[0].as_mut().unwrap().dirty = true;
        gc.bus.exi.sram[0x13] ^= 1;
    }
    run(core, 1);
    assert!(unsafe { fb_mango_card_dirty(core, 0) } && unsafe { fb_mango_sram_dirty(core) });
    unsafe { fb_mango_card_read(core, 0, got.as_mut_ptr(), card) };
    unsafe { fb_mango_sram_read(core, sram.as_mut_ptr(), 64) };
    assert!(!unsafe { fb_mango_card_dirty(core, 0) } && !unsafe { fb_mango_sram_dirty(core) }, "read: clean");

    unsafe { fb_mango_card_insert(core, 1, true) };
    assert_eq!(
        mango_ffi::machine(unsafe { &*core }).bus.exi.cards[1].as_ref().map(|c| c.data[0x2000]),
        Some(7),
        "B goes in with what was written to it"
    );
    unsafe { fb_mango_card_insert(core, 0, false) };
    assert!(mango_ffi::machine(unsafe { &*core }).bus.exi.cards[0].is_none());
    assert_eq!(unsafe { fb_mango_card_read(core, 0, got.as_mut_ptr(), card) }, card, "a card out of its slot still reads");
    assert_eq!(got[0x2000], 9);
    assert_eq!(unsafe { fb_mango_reset(core) }, FbStatus::Ok);
    assert!(mango_ffi::machine(unsafe { &*core }).bus.exi.cards[1].is_some(), "a reset keeps the cards where they are");
    unsafe { fb_mango_destroy(core) };
}

/// A copy of hello.iso whose game code is `code` (another game, or another region).
fn recoded(code: &[u8; 6]) -> Box<Image> {
    let mut img = image("hello.iso");
    img.bytes[..6].copy_from_slice(code);
    img
}

/// Rule (f), (k) and the probe on our discs; a DOL's id; truncated images are FB_ERR_IO.
#[test]
fn identity_region_and_probe() {
    let img = image("hello.iso");
    let core = create(&img);
    assert_eq!(text(|p, n| unsafe { fb_mango_title(core, p, n) }), "Mango test program: hello");
    assert_eq!(unsafe { fb_mango_region(core) }, FB_MANGO_REGION_USA);
    unsafe { fb_mango_destroy(core) };

    for (code, region) in [
        (b"MNGP01", FB_MANGO_REGION_EUR),
        (b"MNGU01", FB_MANGO_REGION_EUR),
        (b"MNGJ01", FB_MANGO_REGION_JPN),
        (b"MNGK01", FB_MANGO_REGION_USA),
    ] {
        let img = recoded(code);
        let (mut id, mut title, mut r) = ([0u8; 32], [0u8; 64], 99u32);
        let st = unsafe { fb_mango_probe(&file(&img), id.as_mut_ptr().cast(), 32, title.as_mut_ptr().cast(), 64, &mut r) };
        assert_eq!(st, FbStatus::Ok);
        let id = std::ffi::CStr::from_bytes_until_nul(&id).unwrap().to_str().unwrap();
        assert_eq!((id, r), (String::from_utf8_lossy(code).to_ascii_lowercase().as_str(), region));
        assert!(title.starts_with(b"Mango test program: hello\0"));
    }
    let null = std::ptr::null_mut();
    assert_eq!(unsafe { fb_mango_probe(&file(&img), null, 0, null, 0, std::ptr::null_mut()) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_probe(std::ptr::null(), null, 0, null, 0, std::ptr::null_mut()) }, FbStatus::ErrArg);
    let junk = Image { bytes: vec![0x5A; 64 << 10], fail_from: u64::MAX };
    assert_eq!(unsafe { fb_mango_probe(&file(&junk), null, 0, null, 0, std::ptr::null_mut()) }, FbStatus::ErrRom);

    // Shorter than the header says: the FST ends at 1000Ch; a CISO's block map names more blocks.
    let mut st = FbStatus::Ok;
    let short = Image { bytes: img.bytes[..0x10000].to_vec(), fail_from: u64::MAX };
    assert!(unsafe { fb_mango_create_disc(&file(&short), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrIo);
    assert_eq!(unsafe { fb_mango_probe(&file(&short), null, 0, null, 0, std::ptr::null_mut()) }, FbStatus::ErrIo);
    let ciso = mango_core::disc::build::build_ciso(&img.bytes, 0x8000);
    let short = Image { bytes: ciso[..ciso.len() - 0x800].to_vec(), fail_from: u64::MAX };
    assert!(unsafe { fb_mango_create_disc(&file(&short), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrIo);

    let dol = program("hello.dol");
    let core = unsafe { fb_mango_create(dol.as_ptr(), dol.len(), std::ptr::null(), 0, &mut st) };
    assert_eq!(text(|p, n| unsafe { fb_mango_game_id(core, p, n) }), format!("gc-{:016x}", fnv1a(&dol)));
    assert_eq!(text(|p, n| unsafe { fb_mango_disc_id(core, p, n) }), "");
    assert_eq!(text(|p, n| unsafe { fb_mango_title(core, p, n) }), "");
    assert_eq!(unsafe { fb_mango_region(core) }, FB_MANGO_REGION_USA);
    assert_eq!(unsafe { fb_mango_set_disc(core, &file(&img), 1) }, FbStatus::ErrRom, "a DOL has no disc to change");
    unsafe { fb_mango_destroy(core) };
}

/// v1.3's swap: the lid opens (the game sees DICVR's cover bit and its interrupt), closes on the
/// new disc SWAP_FIELDS fields later; another game or region is FB_ERR_ROM and changes nothing;
/// a reset boots the disc now in the drive.
#[test]
fn set_disc_swaps_through_the_lid() {
    let img = image("hello.iso");
    let core = create(&img);
    software(core);
    run(core, 10);
    let cover = |c: *mut FbCore| mango_ffi::machine(unsafe { &*c }).bus.di.cover_open();
    let other = recoded(b"MNGP01");
    assert_eq!(unsafe { fb_mango_set_disc(core, &file(&other), 1) }, FbStatus::ErrRom);
    assert!(!cover(core), "a refused disc changes nothing");
    let mut second = image("hello.iso");
    second.bytes[6] = 1; // disc 2 of the same game
    assert_eq!(unsafe { fb_mango_set_disc(core, &file(&second), 1) }, FbStatus::Ok);
    drop(img); // the first disc's callbacks are free once set_disc returns
    assert!(cover(core));
    assert_eq!(text(|p, n| unsafe { fb_mango_disc_id(core, p, n) }), "mnge01-1-00");
    run(core, SWAP_FIELDS as u32);
    assert!(cover(core), "open for SWAP_FIELDS fields");
    run(core, 1);
    assert!(!cover(core), "then closed");
    assert_eq!(unsafe { fb_mango_set_disc(core, std::ptr::null(), 0) }, FbStatus::Ok);
    run(core, 100);
    assert!(cover(core), "count 0 leaves the lid open");
    assert_eq!(unsafe { fb_mango_set_disc(core, &file(&second), 1) }, FbStatus::Ok);
    run(core, 2);
    assert!(!cover(core), "already open long enough: it closes");
    assert_eq!(unsafe { fb_mango_reset(core) }, FbStatus::Ok);
    assert_eq!(text(|p, n| unsafe { fb_mango_disc_id(core, p, n) }), "mnge01-1-00", "a reset boots the disc in the drive");
    unsafe { fb_mango_destroy(core) };
}

/// Rule (a) on mango-sw: the scale is asked and kept, in effect 1; out of range is FB_ERR_ARG.
/// Rule (c): a directory that does not exist is FB_ERR_ARG, NULL or "" is none.
#[test]
fn scale_and_cache_dir_arguments() {
    let img = image("hello.iso");
    let core = create(&img);
    software(core);
    assert_eq!(unsafe { fb_mango_set_render_scale(core, 0) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_set_render_scale(core, 5) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_set_render_scale(core, 2) }, FbStatus::Ok);
    run(core, 2);
    let s = status(core);
    assert_eq!((s.scale, s.asked_scale, s.max_scale), (1, 2, 1));
    assert_eq!((picture(core).0, picture(core).1), (640, 480), "1x on mango-sw");
    let dir = std::env::temp_dir();
    let missing = dir.join("mango-ffi-no-such-dir");
    let c = |p: &std::path::Path| std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { fb_mango_set_cache_dir(core, c(&missing).as_ptr()) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_set_cache_dir(core, c(&dir).as_ptr()) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_set_cache_dir(core, c"".as_ptr()) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_set_cache_dir(core, std::ptr::null()) }, FbStatus::Ok);
    unsafe { fb_mango_destroy(core) };
}

/// Rule (e): the JIT on and off give the same machine (the RAM after 600 fields); where the build
/// has none, set_jit(true) is FB_ERR_ARG.
#[test]
fn the_jit_changes_nothing_but_speed() {
    let img = image("hello.iso");
    let ram = |jit: bool| {
        let core = create(&img);
        software(core);
        let st = unsafe { fb_mango_set_jit(core, jit) };
        if jit && !jit_supported() {
            assert_eq!(st, FbStatus::ErrArg);
            unsafe { fb_mango_destroy(core) };
            return None;
        }
        assert_eq!(st, FbStatus::Ok);
        run(core, 600);
        assert_eq!(unsafe { fb_mango_jit(core) }, jit);
        let m = mango_ffi::machine(unsafe { &*core }).bus.ram.to_vec();
        let pic = picture(core);
        unsafe { fb_mango_destroy(core) };
        Some((m, pic))
    };
    let off = ram(false).unwrap();
    if let Some(on) = ram(true) {
        assert!(on == off, "the same RAM and picture after 600 fields");
    }
    assert!(!unsafe { fb_mango_jit(std::ptr::null()) });
}

/// Rule (a) on a GPU (MANGO_GPU=1): frame_size doubles at 2x and the pointer is re-read; a state
/// saved at 2x loads at 1x and on mango-sw, and its machine part equals a 1x state's (rule (i)).
#[test]
fn gpu_render_scale() {
    if std::env::var("MANGO_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: MANGO_GPU=1 runs it on a GPU");
        return;
    }
    let img = image("gxtest3.iso");
    let one = create(&img);
    run(one, 10);
    let at1 = save(one);
    unsafe { fb_mango_destroy(one) };

    let two = create(&img);
    assert_eq!(unsafe { fb_mango_set_render_scale(two, 2) }, FbStatus::Ok);
    run(two, 10);
    let s = status(two);
    assert_eq!((s.scale, s.asked_scale), (2, 2), "{}", note(two));
    let (w, h, _) = picture(two);
    assert_eq!((w, h), (1280, 960));
    let at2 = save(two);
    // The machine part matches a 1x state's but for RAM the GPU's copies wrote: a copy to RAM is
    // box-downsampled from the EFB at the scale, so its bytes can differ from 1x's (the CPU, the
    // devices and every other byte do not).
    let (m1, m2) = (split(&at1).0, split(&at2).0);
    assert_eq!(m1.len(), m2.len());
    let ram = m1.windows(4).position(|w| w == b"RAM ").expect("a RAM section") + 8;
    let ram = ram..ram + (24 << 20);
    let differ: Vec<usize> = (0..m1.len()).filter(|&i| m1[i] != m2[i]).collect();
    eprintln!("2x against 1x at field 10: {} RAM bytes differ", differ.len());
    assert!(differ.iter().all(|i| ram.contains(i)), "only RAM the copies wrote differs");
    assert_eq!(unsafe { fb_mango_set_render_scale(two, 1) }, FbStatus::Ok);
    run(two, 1);
    assert_eq!((picture(two).0, status(two).scale), (640, 1));
    assert_eq!(unsafe { fb_mango_state_load(two, at2.as_ptr(), at2.len()) }, FbStatus::Ok, "2x's state at 1x");
    unsafe { fb_mango_destroy(two) };

    let sw = create(&img);
    software(sw);
    run(sw, 1);
    assert_eq!(unsafe { fb_mango_state_load(sw, at2.as_ptr(), at2.len()) }, FbStatus::Ok, "and on mango-sw");
    unsafe { fb_mango_destroy(sw) };
}
