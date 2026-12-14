use godot::prelude::*;
use memmap2::Mmap;
use std::hash::Hasher;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const DIR: &str = "/dev/shm/ships3";
const MAGIC: u64 = 0x5348_4D33_5348_4950;
/// Data starts here so any element type is aligned.
const HEAD: usize = 64;

/// Read-only tables live in files every process maps, one physical copy per machine; SHIPS_SHM=0 keeps them private.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_SHM").map_or(true, |v| v != "0") && Path::new(DIR).parent().is_some_and(|p| p.is_dir()))
}

/// An immutable slice, owned or mapped; clones share it.
pub(crate) enum Shared<T> {
    Heap(Arc<[T]>),
    Map(Arc<Mmap>, usize),
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        match self {
            Shared::Heap(a) => Shared::Heap(a.clone()),
            Shared::Map(m, n) => Shared::Map(m.clone(), *n),
        }
    }
}

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Shared::Heap(Arc::from(Vec::new()))
    }
}

impl<T> Deref for Shared<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Shared::Heap(a) => a,
            Shared::Map(m, n) => unsafe { std::slice::from_raw_parts(m.as_ptr().add(HEAD) as *const T, *n) },
        }
    }
}

impl<T: Copy> Shared<T> {
    /// Mapped when enabled, else owned.
    pub(crate) fn new(tag: &str, v: Vec<T>) -> Self {
        if !enabled() || v.is_empty() {
            return Shared::Heap(v.into());
        }
        let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v.as_slice())) };
        match map(tag, bytes) {
            Ok(m) => Shared::Map(m, v.len()),
            Err(e) => {
                godot_error!("shm: {tag} not shared: {e}");
                Shared::Heap(v.into())
            }
        }
    }

    /// `bytes` reinterpreted as native T, mapped.
    pub(crate) fn from_bytes(tag: &str, bytes: &[u8]) -> Result<Self, String> {
        let n = bytes.len() / std::mem::size_of::<T>();
        map(tag, bytes).map(|m| Shared::Map(m, n))
    }
}

/// The mapping some process stored under `tag` and `id`; None when there is none yet or sharing is off.
pub(crate) fn find<T: Copy>(tag: &str, id: u64) -> Option<Shared<T>> {
    if !enabled() {
        return None;
    }
    let m = open_any(&named_path(tag, id))?;
    let n = (m.len() - HEAD) / std::mem::size_of::<T>();
    Some(Shared::Map(Arc::new(m), n))
}

/// Stores `v` under `tag` and `id` for every process to `find`; owned when sharing is off or the write fails.
pub(crate) fn put<T: Copy>(tag: &str, id: u64, v: Vec<T>) -> Shared<T> {
    if !enabled() || v.is_empty() {
        return Shared::Heap(v.into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v.as_slice())) };
    let path = named_path(tag, id);
    match write(&path, &format!("{tag}_{id:016x}"), bytes).and_then(|_| open_any(&path).ok_or_else(|| "written file does not map".into())) {
        Ok(m) => Shared::Map(Arc::new(m), v.len()),
        Err(e) => {
            godot_error!("shm: {tag} not shared: {e}");
            Shared::Heap(v.into())
        }
    }
}

fn named_path(tag: &str, id: u64) -> PathBuf {
    PathBuf::from(DIR).join(format!("{tag}_{id:016x}.shm"))
}

/// A complete mapping of any length: the header's length matches the file.
fn open_any(p: &Path) -> Option<Mmap> {
    let m = unsafe { Mmap::map(&std::fs::File::open(p).ok()?) }.ok()?;
    let ok = m.len() >= HEAD && m[..8] == MAGIC.to_le_bytes() && u64::from_le_bytes(m[8..16].try_into().ok()?) as usize == m.len() - HEAD;
    ok.then_some(m)
}

/// The file holding `bytes`, named by their hash; the first process to miss writes it and renames it in.
fn map(tag: &str, bytes: &[u8]) -> Result<Arc<Mmap>, String> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(bytes);
    let name = format!("{tag}_{:016x}_{}", h.finish(), bytes.len());
    let path = PathBuf::from(DIR).join(format!("{name}.shm"));
    let open = |p: &Path| -> Option<Mmap> {
        let m = unsafe { Mmap::map(&std::fs::File::open(p).ok()?) }.ok()?;
        (m.len() == HEAD + bytes.len() && m[..8] == MAGIC.to_le_bytes()).then_some(m)
    };
    if let Some(m) = open(&path) {
        return Ok(Arc::new(m));
    }
    write(&path, &name, bytes)?;
    open(&path).map(Arc::new).ok_or_else(|| "written file does not map".into())
}

fn write(path: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(DIR).map_err(|e| e.to_string())?;
    sweep();
    let mut out = Vec::with_capacity(HEAD + bytes.len());
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.resize(HEAD, 0);
    out.extend_from_slice(bytes);
    let tmp = PathBuf::from(DIR).join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, out).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Opening a file refreshes its atime at least daily (relatime); unlinking one still mapped leaves its mappings intact.
fn sweep() {
    const STALE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
    let Ok(dir) = std::fs::read_dir(DIR) else { return };
    for e in dir.flatten() {
        if e.metadata().and_then(|m| m.accessed()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_matches_heap_and_is_reused() {
        if !enabled() {
            return;
        }
        let v: Vec<u64> = (0..100_003u64).map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (i << 7)).collect();
        let (a, b) = (Shared::new("test", v.clone()), Shared::new("test", v.clone()));
        let (Shared::Map(..), Shared::Map(..)) = (&a, &b) else { panic!("not mapped") };
        assert_eq!(&*a, v.as_slice());
        assert_eq!(&*b, v.as_slice());
        let f: Vec<f32> = vec![f32::NAN, -0.0, 1.5, f32::INFINITY, 3.25e-30];
        let s = Shared::new("test", f.clone());
        assert!(s.iter().zip(&f).all(|(x, y)| x.to_bits() == y.to_bits()));
        let bytes: Vec<u8> = v.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(&*Shared::<u64>::from_bytes("test", &bytes).unwrap(), v.as_slice());
        for e in std::fs::read_dir(DIR).unwrap().flatten() {
            if e.file_name().to_string_lossy().starts_with("test_") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}
