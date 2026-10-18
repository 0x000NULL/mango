//! The driver's pipeline cache on disk (M3-DESIGN, start-up; its rules): in the
//! frontend's per-user cache directory, named by its key (the wgpu version, the adapter and its
//! driver, and our shaders' hash), at most `KEEP` files with the oldest deleted first. Each file
//! is our header (magic, length, a hash of the rest) and the bytes wgpu's `get_data` gave. A file
//! that is missing, short, corrupt or for something else is ignored and rewritten, never fatal,
//! and wgpu only ever sees bytes it wrote. Deleting the cache changes only timing.

use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"MNGOPC01";
const KEEP: usize = 4;
const EXT: &str = "pipecache";

fn fnv64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01B3))
}

/// The cache's file name: wgpu's key for the adapter (None where the backend keeps no cache),
/// the adapter's driver, wgpu's version and the shaders.
fn file_name(info: &wgpu::AdapterInfo) -> Option<String> {
    let key = wgpu::util::pipeline_cache_key(info)?;
    let shaders = fnv64(
        concat!(include_str!("uber.wgsl"), include_str!("clear.wgsl"), include_str!("copy.wgsl"), include_str!("copy_tex.wgsl")).as_bytes(),
    );
    let driver = fnv64(format!("{} {}", info.driver, info.driver_info).as_bytes());
    Some(format!("mango-{key}-wgpu30.0.1-{driver:016x}-{shaders:016x}.{EXT}"))
}

/// The payload of a file we wrote, if it is whole.
fn read(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let (head, rest) = bytes.split_at_checked(24)?;
    let len = u64::from_le_bytes(head[8..16].try_into().unwrap()) as usize;
    let hash = u64::from_le_bytes(head[16..24].try_into().unwrap());
    (&head[..8] == MAGIC && rest.len() == len && fnv64(rest) == hash).then(|| rest.to_vec())
}

/// The device's pipeline cache, seeded from its file in `dir` when that is ours and whole, and
/// the file to save it to.
pub fn open(gpu: &crate::device::Gpu, dir: &Path) -> (Option<wgpu::PipelineCache>, Option<PathBuf>) {
    let Some(name) = file_name(&gpu.adapter.get_info()) else { return (None, None) };
    let path = dir.join(name);
    let data = read(&path);
    // SAFETY: `data` is only ever bytes this module saved from `PipelineCache::get_data` (the
    // header's hash proves the file whole), and `fallback` makes wgpu start empty if they are for
    // another device or driver.
    let cache = unsafe {
        gpu.device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("mango pipelines"),
            data: data.as_deref(),
            fallback: true,
        })
    };
    (Some(cache), Some(path))
}

/// Write the cache's bytes to `path` through a temporary file and a rename, then keep only the
/// newest `KEEP` cache files in its directory. Failures are ignored: the cache is only a speed-up.
pub fn save(path: &Path, data: &[u8]) {
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut bytes = Vec::with_capacity(24 + data.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&(data.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&fnv64(data).to_le_bytes());
    bytes.extend_from_slice(data);
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &bytes).is_err() || std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == EXT) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("mango-")))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in files.into_iter().skip(KEEP) {
        if old != path {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// Delete every pipeline cache file of ours in `dir` (Settings › Shader cache › Clear); other
/// files are left alone. Returns how many went.
pub fn clear(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == EXT) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("mango-")))
        .filter(|p| std::fs::remove_file(p).is_ok())
        .count()
}

/// The per-user cache directory for a frontend: MANGO_CACHE_DIR, else the platform's (Windows
/// %LOCALAPPDATA%\mango\cache, macOS ~/Library/Caches/mango, else $XDG_CACHE_HOME/mango or
/// ~/.cache/mango). Never beside discs or the executable.
pub fn user_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = env("MANGO_CACHE_DIR") {
        return Some(d);
    }
    if cfg!(windows) {
        return env("LOCALAPPDATA").map(|d| d.join("mango").join("cache"));
    }
    if cfg!(target_os = "macos") {
        return env("HOME").map(|d| d.join("Library").join("Caches").join("mango"));
    }
    env("XDG_CACHE_HOME").map(|d| d.join("mango")).or_else(|| env("HOME").map(|d| d.join(".cache").join("mango")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_checked_whole() {
        let dir = std::env::temp_dir().join(format!("mango-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join(format!("mango-x.{EXT}"));
        save(&f, b"pipelines");
        assert_eq!(read(&f).as_deref(), Some(&b"pipelines"[..]));
        // A flipped byte, a truncation, garbage: all ignored.
        let mut b = std::fs::read(&f).unwrap();
        *b.last_mut().unwrap() ^= 1;
        std::fs::write(&f, &b).unwrap();
        assert_eq!(read(&f), None);
        std::fs::write(&f, &b[..20]).unwrap();
        assert_eq!(read(&f), None);
        std::fs::write(&f, b"not a cache at all, just bytes").unwrap();
        assert_eq!(read(&f), None);
        // Only the newest KEEP files stay.
        for i in 0..6 {
            save(&dir.join(format!("mango-{i}.{EXT}")), b"x");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let n = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == EXT)).count();
        assert_eq!(n, KEEP);
        // Clear takes our files and leaves the rest.
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
        assert_eq!(clear(&dir), KEEP);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "only notes.txt is left");
        assert_eq!(clear(&dir.join("missing")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
