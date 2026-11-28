//! What a shader keeps in memory of its container and of its translation's
//! host code (DXIL), and where each comes back from once let go.
//!
//! A run kept 19,104 containers (189 MB) and 4,576 translations (259 MB of
//! host code) for its whole length, and process commit is what the title has
//! died of. The containers are read to translate (and by a few diagnostics);
//! the host code only when a host pipeline is built, all of which happens
//! while the title loads. So what has not been read for [`IDLE_MS`] is let
//! go, on a thread of our own ([`Held::let_go`]):
//!
//! - the host code (`VICTORY_DXIL_FROM_DISK`, on unless `0`) when it lies in
//!   its shader cache entry and the container can still be had: a build that
//!   wants it again reads the entry back (checked against the host code's
//!   BLAKE3), else translates the container again (checked the same way);
//! - the container (`VICTORY_SHADER_BYTES_DROP`, on unless `0`) once it is
//!   in the spill file (`VICTORY_SHADER_SPILL`, on unless `0`: one file of the
//!   run's containers in the shader cache folder, deleted when the process
//!   ends), read back from there (checked against its content hash); without
//!   the spill file only a container that translated, whose host code then
//!   stays in memory for good.
//!
//! So the host code is always in memory, or in its entry with the container
//! to translate again; the container always in memory, in the spill file, or
//! no longer needed for the translation.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};

/// What is not read for this long is let go.
pub(super) const IDLE_MS: u64 = 30_000;

/// In memory now: containers and their bytes, host codes and their bytes.
pub(super) static IN_MEMORY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the start: bytes of containers let go, of host code let go, of
/// containers read back, of host code read back (from the entry, or
/// translated again).
pub(super) static LET_GO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Milliseconds since the first call.
pub(super) fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Which of the bytes may be let go.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rules {
    pub(super) containers: bool,
    pub(super) dxil: bool,
}

/// One file the containers are written to, end on end, and read back from
/// by place. Nobody else opens it; it goes when the process ends.
pub(super) struct Spill {
    file: std::fs::File,
    end: Mutex<u64>,
}

impl Spill {
    /// A new file at `path` (it must not exist).
    pub(super) fn create(path: &Path) -> std::io::Result<Spill> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const GENERIC_READ: u32 = 0x8000_0000;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const DELETE: u32 = 0x0001_0000;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            // Not shared: nobody deletes or changes it under us; the system
            // deletes it when the handle closes, at the end of the process
            // however it ends.
            options
                .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
                .share_mode(0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        }
        let file = options.open(path)?;
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(path);
        Ok(Spill { file, end: Mutex::new(0) })
    }

    /// Writes `bytes` at the end: their place.
    pub(super) fn append(&self, bytes: &[u8]) -> std::io::Result<u64> {
        let mut end = self.end.lock().unwrap_or_else(|e| e.into_inner());
        let at = *end;
        let mut done = 0;
        while done < bytes.len() {
            let n = write_at(&self.file, &bytes[done..], at + done as u64)?;
            if n == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            done += n;
        }
        *end += bytes.len() as u64;
        Ok(at)
    }

    /// The `len` bytes at `at`.
    pub(super) fn read(&self, at: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let mut out = vec![0u8; len];
        let mut done = 0;
        while done < len {
            let n = read_at(&self.file, &mut out[done..], at + done as u64)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(out)
    }
}

#[cfg(windows)]
fn write_at(file: &std::fs::File, bytes: &[u8], at: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, bytes, at)
}
#[cfg(windows)]
fn read_at(file: &std::fs::File, bytes: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, bytes, at)
}
#[cfg(unix)]
fn write_at(file: &std::fs::File, bytes: &[u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, bytes, at)
}
#[cfg(unix)]
fn read_at(file: &std::fs::File, bytes: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, bytes, at)
}

#[derive(Default)]
struct State {
    container: Option<Arc<[u8]>>,
    /// Its place in the spill file, once written there.
    spilled: Option<u64>,
    /// The translation's host code, once set ([`Held::set_dxil`]).
    dxil: Option<Arc<[u8]>>,
    has_dxil: bool,
    dxil_hash: [u8; 32],
    /// The shader cache entry it lies in.
    entry: Option<PathBuf>,
    /// The container went without the spill file: the host code stays.
    pinned: bool,
}

/// A container's bytes and its translation's host code.
pub(crate) struct Held {
    /// The container's BLAKE3.
    key: [u8; 32],
    len: usize,
    state: Mutex<State>,
    /// When the container, the host code were last asked for ([`now_ms`]).
    used: AtomicU64,
    dxil_used: AtomicU64,
}

fn count(at: usize, n: u64, bytes: u64, add: bool) {
    if add {
        IN_MEMORY[at].fetch_add(n, Relaxed);
        IN_MEMORY[at + 1].fetch_add(bytes, Relaxed);
    } else {
        IN_MEMORY[at].fetch_sub(n, Relaxed);
        IN_MEMORY[at + 1].fetch_sub(bytes, Relaxed);
    }
}

fn warn_once(said: &AtomicU64, what: impl FnOnce()) {
    if said.fetch_add(1, Relaxed) < 8 {
        what();
    }
}

impl Held {
    /// `bytes`, whose BLAKE3 is `key`.
    pub(super) fn new(bytes: &[u8], key: [u8; 32]) -> Held {
        count(0, 1, bytes.len() as u64, true);
        Held {
            key,
            len: bytes.len(),
            state: Mutex::new(State {
                container: Some(bytes.into()),
                ..State::default()
            }),
            used: AtomicU64::new(now_ms()),
            dxil_used: AtomicU64::new(now_ms()),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The container if it is in memory, without counting as a use.
    pub(super) fn peek(&self) -> Option<Arc<[u8]>> {
        self.lock().container.clone()
    }

    /// The container: from memory, else read back from the spill file. `None`
    /// only if it was let go without it (or the file does not read back).
    pub(super) fn container(&self, spill: Option<&Spill>) -> Option<Arc<[u8]>> {
        self.used.store(now_ms(), Relaxed);
        let mut s = self.lock();
        self.container_in(&mut s, spill)
    }

    fn container_in(&self, s: &mut State, spill: Option<&Spill>) -> Option<Arc<[u8]>> {
        if let Some(c) = &s.container {
            return Some(c.clone());
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let (Some(at), Some(spill)) = (s.spilled, spill) else {
            return None;
        };
        match spill.read(at, self.len) {
            Ok(bytes) if *blake3::hash(&bytes).as_bytes() == self.key => {
                let c: Arc<[u8]> = bytes.into();
                count(0, 1, self.len as u64, true);
                LET_GO[2].fetch_add(self.len as u64, Relaxed);
                s.container = Some(c.clone());
                Some(c)
            }
            Ok(_) => {
                warn_once(&SAID, || tracing::error!(at, len = self.len, "a shader container read back from the spill file is not the one written"));
                None
            }
            Err(e) => {
                warn_once(&SAID, || tracing::error!(%e, at, len = self.len, "a shader container does not read back from the spill file"));
                None
            }
        }
    }

    /// The translation's host code, and the shader cache entry it lies in.
    pub(super) fn set_dxil(&self, dxil: Vec<u8>, entry: Option<PathBuf>) {
        let mut s = self.lock();
        if s.has_dxil {
            return;
        }
        count(2, 1, dxil.len() as u64, true);
        s.dxil_hash = *blake3::hash(&dxil).as_bytes();
        s.dxil = Some(dxil.into());
        s.has_dxil = true;
        s.entry = entry;
        self.dxil_used.store(now_ms(), Relaxed);
    }

    /// The host code: from memory, else from its entry (`from_entry`), else
    /// translated again from the container (`again`); what comes back is
    /// checked against what was set. `None` if none was set or none of
    /// them gives it back.
    pub(super) fn dxil(
        &self,
        spill: Option<&Spill>,
        from_entry: impl FnOnce(&Path) -> Option<Vec<u8>>,
        again: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
    ) -> Option<Arc<[u8]>> {
        self.dxil_used.store(now_ms(), Relaxed);
        let mut s = self.lock();
        if !s.has_dxil {
            return None;
        }
        if let Some(d) = &s.dxil {
            return Some(d.clone());
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let hash = s.dxil_hash;
        let same = |d: &Vec<u8>| *blake3::hash(d).as_bytes() == hash;
        let mut got = s.entry.as_deref().and_then(from_entry).filter(same);
        if got.is_none() {
            warn_once(&SAID, || {
                tracing::warn!(entry = ?s.entry, "a translation's host code is not in its shader cache entry any more; translated again")
            });
            got = self.container_in(&mut s, spill).and_then(|c| again(&c)).filter(same);
        }
        let Some(d) = got else {
            warn_once(&SAID, || tracing::error!(entry = ?s.entry, "a translation's host code could not be had again; its pipeline is not made"));
            return None;
        };
        let d: Arc<[u8]> = d.into();
        count(2, 1, d.len() as u64, true);
        LET_GO[3].fetch_add(d.len() as u64, Relaxed);
        s.dxil = Some(d.clone());
        Some(d)
    }

    /// Lets go of what has not been asked for since `now - idle` and may go
    /// (see the module): the host code first, then the container
    /// (`translated`: whether its translation was made, failed, or is not
    /// yet). Skips it if another thread holds it. The bytes let go.
    pub(super) fn let_go(&self, now: u64, idle: u64, translated: Option<bool>, spill: Option<&Spill>, rules: Rules) -> u64 {
        let mut s = match self.state.try_lock() {
            Ok(s) => s,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return 0,
        };
        let idle_since = |at: &AtomicU64| at.load(Relaxed).saturating_add(idle) <= now;
        let mut freed = 0;
        if rules.dxil
            && !s.pinned
            && s.entry.is_some()
            && (s.container.is_some() || s.spilled.is_some())
            && idle_since(&self.dxil_used)
            && let Some(d) = s.dxil.take()
        {
            count(2, 1, d.len() as u64, false);
            LET_GO[1].fetch_add(d.len() as u64, Relaxed);
            freed += d.len() as u64;
        }
        if rules.containers && idle_since(&self.used) && let Some(c) = s.container.clone() {
            if s.spilled.is_none()
                && let Some(spill) = spill
            {
                match spill.append(&c) {
                    Ok(at) => s.spilled = Some(at),
                    Err(e) => {
                        static SAID: AtomicU64 = AtomicU64::new(0);
                        warn_once(&SAID, || tracing::warn!(%e, "a shader container could not be written to the spill file; it stays in memory unless it translated"));
                    }
                }
            }
            let free = if s.spilled.is_some() {
                true
            } else if translated == Some(true) && s.dxil.is_some() {
                s.pinned = true;
                true
            } else {
                false
            };
            if free {
                s.container = None;
                count(0, 1, self.len as u64, false);
                LET_GO[0].fetch_add(self.len as u64, Relaxed);
                freed += self.len as u64;
            }
        }
        freed
    }

    /// Whether the container, the host code are in memory.
    #[cfg(test)]
    fn in_memory(&self) -> (bool, bool) {
        let s = self.lock();
        (s.container.is_some(), s.dxil.is_some())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let s = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if s.container.is_some() {
            count(0, 1, self.len as u64, false);
        }
        if let Some(d) = &s.dxil {
            count(2, 1, d.len() as u64, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: Rules = Rules { containers: true, dxil: true };

    fn held(bytes: &[u8]) -> Held {
        Held::new(bytes, *blake3::hash(bytes).as_bytes())
    }

    fn later() -> u64 {
        now_ms() + 1
    }

    fn never(_: &[u8]) -> Option<Vec<u8>> {
        panic!("not translated again")
    }

    #[test]
    fn held_bytes_go_to_the_spill_file_and_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::create(&dir.path().join("spill")).unwrap();
        let (a, b) = (held(b"the first container"), held(b"another container, longer"));
        // Not idle yet: kept.
        assert_eq!(a.let_go(now_ms(), 60_000, None, Some(&spill), BOTH), 0);
        assert_eq!(a.in_memory(), (true, false));
        // Never translated: written to the file and let go.
        assert_eq!(a.let_go(later(), 0, None, Some(&spill), BOTH), 19);
        assert_eq!(b.let_go(later(), 0, Some(false), Some(&spill), BOTH), 25);
        assert_eq!(a.in_memory(), (false, false));
        assert_eq!(&*b.container(Some(&spill)).unwrap(), b"another container, longer");
        assert_eq!(&*a.container(Some(&spill)).unwrap(), b"the first container");
        // Read back, then let go again without a second write.
        assert_eq!(a.let_go(later(), 0, None, Some(&spill), BOTH), 19);
        assert_eq!(*spill.end.lock().unwrap(), 19 + 25);
        assert_eq!(&*a.container(Some(&spill)).unwrap(), b"the first container");
    }

    #[test]
    fn without_the_spill_file_only_translated_containers_go_and_their_code_stays() {
        let (a, b) = (held(b"translated"), held(b"not translated"));
        a.set_dxil(b"DXBC a".to_vec(), Some(PathBuf::from("entry that is never read")));
        // Not translated: kept.
        assert_eq!(b.let_go(later(), 0, None, None, Rules { containers: true, dxil: false }), 0);
        assert_eq!(b.let_go(later(), 0, Some(false), None, Rules { containers: true, dxil: false }), 0);
        // Translated: the container goes, the host code stays for good.
        assert_eq!(a.let_go(later(), 0, Some(true), None, Rules { containers: true, dxil: false }), 10);
        assert_eq!(a.in_memory(), (false, true));
        assert_eq!(a.let_go(later(), 0, Some(true), None, BOTH), 0);
        assert_eq!(&*a.dxil(None, |_| panic!("not read"), never).unwrap(), b"DXBC a");
        assert!(a.container(None).is_none(), "gone without the file");
    }

    #[test]
    fn host_code_comes_back_from_its_entry_or_is_translated_again() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::create(&dir.path().join("spill")).unwrap();
        let entry = dir.path().join("entry");
        std::fs::write(&entry, b"DXBC code").unwrap();
        let read = |p: &Path| std::fs::read(p).ok();
        let a = held(b"container a");
        a.set_dxil(b"DXBC code".to_vec(), Some(entry.clone()));
        // Both go: the code (its entry is there), the container (to the file).
        assert_eq!(a.let_go(later(), 0, Some(true), Some(&spill), BOTH), 9 + 11);
        assert_eq!(a.in_memory(), (false, false));
        let back = LET_GO[3].load(Relaxed);
        assert_eq!(&*a.dxil(Some(&spill), read, never).unwrap(), b"DXBC code");
        assert!(LET_GO[3].load(Relaxed) >= back + 9);
        // The entry gone: translated again from the container in the file.
        assert_eq!(a.let_go(later(), 0, Some(true), Some(&spill), BOTH), 9);
        std::fs::remove_file(&entry).unwrap();
        let again = |c: &[u8]| {
            assert_eq!(c, b"container a");
            Some(b"DXBC code".to_vec())
        };
        assert_eq!(&*a.dxil(Some(&spill), read, again).unwrap(), b"DXBC code");
        // An entry with other code, and a translation that differs: refused.
        // (The container read back for it goes again too.)
        assert_eq!(a.let_go(later(), 0, Some(true), Some(&spill), BOTH), 9 + 11);
        std::fs::write(&entry, b"DXBC other").unwrap();
        assert!(a.dxil(Some(&spill), read, |_| Some(b"DXBC new".to_vec())).is_none());
        assert!(a.dxil(Some(&spill), read, |_| Some(b"DXBC code".to_vec())).is_some());
    }

    #[test]
    fn host_code_without_an_entry_or_a_container_stays() {
        let a = held(b"container without entry");
        a.set_dxil(b"DXBC".to_vec(), None);
        assert_eq!(a.let_go(later(), 0, Some(true), None, Rules { containers: false, dxil: true }), 0);
        let b = held(b"container that went");
        b.set_dxil(b"DXBC b".to_vec(), Some(PathBuf::from("entry")));
        // Its container went first (no spill file): the code is pinned.
        assert_eq!(b.let_go(later(), 0, Some(true), None, Rules { containers: true, dxil: false }), 19);
        assert_eq!(b.let_go(later(), 0, Some(true), None, BOTH), 0);
        assert_eq!(b.in_memory(), (false, true));
        // A shader with no translation has no host code.
        assert!(held(b"x").dxil(None, |_| None, never).is_none());
    }
}
