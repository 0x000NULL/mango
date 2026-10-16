//! The image formats: hello.iso as a plain image, as CISO, and inside a stored and a deflated
//! zip, all boot to the same picture; and the header and apploader parsers on a built image.

use mango_core::disc::build::{DiscSpec, build_ciso, build_gcm};
use mango_test::{Image, boot, frame, frame_hash, open_image, repo_root};
use std::io::Write;
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("images");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn hello_iso() -> Vec<u8> {
    std::fs::read(repo_root().join("tests/roms/bin/hello.iso")).unwrap()
}

fn picture(path: &Path) -> u64 {
    let mut gc = boot(path).unwrap();
    for _ in 0..20 {
        gc.run_frame().unwrap();
    }
    frame_hash(&frame(&gc))
}

fn write_zip(path: &Path, name: &str, data: &[u8], method: zip::CompressionMethod) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default().compression_method(method);
    z.start_file(name, opts).unwrap();
    z.write_all(data).unwrap();
    z.finish().unwrap();
}

#[test]
fn every_container_boots_the_same_picture() {
    let iso = hello_iso();
    let want = picture(&repo_root().join("tests/roms/bin/hello.iso"));

    let ciso = scratch("hello.ciso");
    std::fs::write(&ciso, build_ciso(&iso, 0x800)).unwrap();
    assert_eq!(picture(&ciso), want, "ciso");

    let stored = scratch("hello-stored.zip");
    write_zip(&stored, "Hello (Test).iso", &iso, zip::CompressionMethod::Stored);
    assert_eq!(picture(&stored), want, "stored zip");

    let deflated = scratch("hello-deflated.zip");
    write_zip(&deflated, "hello.iso", &iso, zip::CompressionMethod::Deflated);
    assert_eq!(picture(&deflated), want, "deflated zip");

    let ciso_zip = scratch("hello-ciso.zip");
    write_zip(&ciso_zip, "hello.ciso", &build_ciso(&iso, 0x8000), zip::CompressionMethod::Deflated);
    assert_eq!(picture(&ciso_zip), want, "ciso in a zip");
}

#[test]
fn ciso_reads_absent_blocks_as_zeros() {
    let iso = hello_iso();
    let path = scratch("sparse.ciso");
    std::fs::write(&path, build_ciso(&iso, 0x800)).unwrap();
    let Image::Disc(mut d) = open_image(&path).unwrap() else { panic!("not a disc") };
    assert_eq!(d.size(), iso.len() as u64);
    let mut buf = vec![0u8; iso.len()];
    d.read(0, &mut buf).unwrap();
    assert_eq!(buf, iso);
    // Past the end of the image: zeros.
    let mut tail = [1u8; 64];
    d.read(iso.len() as u64 + 0x100000, &mut tail).unwrap();
    assert_eq!(tail, [0u8; 64]);
}

#[test]
fn header_apploader_and_fst() {
    let code = vec![0x60u8; 64]; // two words of nops repeated; never run
    let dol = vec![0u8; 0x100];
    let img = build_gcm(&DiscSpec {
        id: *b"MNGP01",
        name: "A test disc",
        apploader_date: "2026/10/16",
        apploader_code: &code,
        apploader_entry: 0x8120_0000,
        dol: &dol,
        files: &[("a.bin", b"first"), ("b.bin", b"second")],
    });
    let mut d = mango_test::disc_from_bytes(img.clone()).unwrap();
    assert_eq!(d.header.id(), "MNGP01");
    assert_eq!(d.header.region(), b'P');
    assert_eq!(d.header.name, "A test disc");
    let app = d.apploader().unwrap();
    assert_eq!((app.date.as_str(), app.entry, app.size, app.code.len()), ("2026/10/16", 0x8120_0000, 64, 64));
    // The FST: root with 3 entries, then the two files at their offsets.
    let fst = d.header.fst_offset as usize;
    let be = |o: usize| u32::from_be_bytes(img[o..o + 4].try_into().unwrap());
    assert_eq!(img[fst], 1);
    assert_eq!(be(fst + 8), 3);
    let off = be(fst + 12 + 4) as usize;
    assert_eq!(&img[off..off + 5], b"first");
    let strings = fst + 36;
    assert_eq!(&img[strings..strings + 6], b"a.bin\0");
}

#[test]
fn not_a_gamecube_disc() {
    assert!(mango_test::disc_from_bytes(vec![0u8; 0x8000]).is_err());
}
