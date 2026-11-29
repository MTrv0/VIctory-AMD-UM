//! What the threads that translate lists spend their time on besides
//! translating, for the line ([`super::line`]): the locks they waited for,
//! timed only when another held them, and what they made meanwhile.
//!
//! Why: a translator held a list about 38 % of its time off the processor
//! (`thread CPU` against the time inside `translate`), and nothing said
//! where that went. A lock that is free costs one `try_lock` more than
//! before; only a wait is timed, and only on these threads. Without the
//! `diagnostics` feature nothing is timed and the locks are taken as before.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// What is timed: things made by these threads (a texture's host copy, a
/// title buffer's or window's buffer, staging for an upload, a read-back
/// buffer), waits for new memory to be made resident (inside those), and
/// the locks waited for: the title buffers' map, a heap's queue of textures
/// picked by index, a slot's (`Made`, and the lock of what it keeps), the map of placed textures, a texture
/// copied back waiting for a change of mapping, the windows' map, and a
/// heap's map of dynamic slots taken (`HostHeap::dynamic`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cost {
    Texture,
    Buffer,
    Staging,
    Mapped,
    Lock,
    TextureQueue,
    Slot,
    Placed,
    Mapping,
    ReadBack,
    Windows,
    Dynamic,
}

#[cfg(feature = "diagnostics")]
impl Cost {
    /// The waits for locks among them: what [`waited`] adds up.
    fn is_wait(self) -> bool {
        matches!(
            self,
            Cost::Lock
                | Cost::TextureQueue
                | Cost::Slot
                | Cost::Placed
                | Cost::Mapping
                | Cost::Windows
                | Cost::Dynamic
        )
    }
}

#[cfg(feature = "diagnostics")]
const COUNT: usize = 12;

/// Per [`Cost`], since the last line: times, microseconds, the longest.
#[cfg(feature = "diagnostics")]
static COSTS: [[std::sync::atomic::AtomicU64; 3]; COUNT] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; COUNT];

std::thread_local! {
    /// This thread translates lists.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Microseconds this thread waited for the locks [`Cost::is_wait`]
    /// names, since it began: a list's share of them is the difference
    /// over its pieces.
    static WAITED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// This thread translates lists from now on (or, for tests, no longer).
pub(crate) fn translate_here(on: bool) {
    TRANSLATOR.set(on);
}

/// Microseconds this thread waited for locks so far ([`WAITED`]).
#[inline]
pub(crate) fn waited() -> u64 {
    WAITED.get()
}

/// Times the scope it lives in, on a translating thread only.
pub(crate) struct Timed(#[cfg(feature = "diagnostics")] Option<(Cost, std::time::Instant)>);

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((cost, since)) = self.0 {
            note(cost, since.elapsed().as_micros() as u64);
        }
    }
}

/// `us` microseconds spent on `cost` by this thread.
#[cfg(feature = "diagnostics")]
fn note(cost: Cost, us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let c = &COSTS[cost as usize];
    c[0].fetch_add(1, Relaxed);
    c[1].fetch_add(us, Relaxed);
    c[2].fetch_max(us, Relaxed);
    if cost.is_wait() {
        WAITED.set(WAITED.get() + us);
    }
}

/// [`Timed`] for `cost`.
#[inline]
pub(crate) fn timed(cost: Cost) -> Timed {
    #[cfg(feature = "diagnostics")]
    return Timed(TRANSLATOR.get().then(|| (cost, std::time::Instant::now())));
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = cost;
        Timed()
    }
}

/// `m` locked; the wait timed as `cost` when another holds it.
#[inline]
pub(crate) fn locked<T>(m: &Mutex<T>, cost: Cost) -> MutexGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    match m.try_lock() {
        Ok(guard) => return guard,
        Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = timed(cost);
            return m.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = cost;
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// [`locked`] for reading `m`.
#[inline]
pub(crate) fn read_locked<T>(m: &RwLock<T>, cost: Cost) -> RwLockReadGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    match m.try_read() {
        Ok(guard) => return guard,
        Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = timed(cost);
            return m.read().unwrap_or_else(|e| e.into_inner());
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = cost;
        m.read().unwrap_or_else(|e| e.into_inner())
    }
}

/// [`locked`] for writing `m`.
#[inline]
pub(crate) fn write_locked<T>(m: &RwLock<T>, cost: Cost) -> RwLockWriteGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    match m.try_write() {
        Ok(guard) => return guard,
        Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = timed(cost);
            return m.write().unwrap_or_else(|e| e.into_inner());
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = cost;
        m.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// The costs' part of the line, per frame (and they begin again).
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    const NAMES: [&str; COUNT] = [
        "textures made",
        "buffers made",
        "staging",
        "mapped waits (inside those)",
        "title buffers map lock waits (shadow BUFFERS)",
        "texture queue lock waits",
        "slot lock waits",
        "placed textures lock waits",
        "mapping lock waits",
        "read-back buffers made",
        "windows map lock waits (shadow LOOSE)",
        "dynamic slots lock waits (a heap's next)",
    ];
    let mut out = String::new();
    for (name, c) in NAMES.iter().zip(&COSTS) {
        let (n, us, most) = (c[0].swap(0, Relaxed), c[1].swap(0, Relaxed), c[2].swap(0, Relaxed));
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&format!(
            "{name} {:.1} in {:.2} ms (longest {:.1} ms)",
            n as f64 / frames,
            us as f64 / 1000.0 / frames,
            most as f64 / 1000.0
        ));
    }
    out
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    /// A lock another thread holds is timed on a translating thread, as a
    /// wait for locks; a free one is not, nor one on any other thread.
    #[test]
    fn a_lock_held_by_another_is_timed_on_a_translator_only() {
        // (Its own cost: no other test times the read-back buffers.)
        let cost = Cost::ReadBack;
        let m = std::sync::Arc::new(Mutex::new(0u32));
        let free = || COSTS[cost as usize][0].load(Relaxed);
        translate_here(true);
        let (before, waited_before) = (free(), waited());
        drop(locked(&m, cost));
        assert_eq!(free(), before, "a free lock is not timed");
        let held = m.lock().unwrap();
        let other = {
            let m = m.clone();
            std::thread::spawn(move || {
                translate_here(true);
                *locked(&m, Cost::Mapping) += 1;
                waited()
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(30));
        drop(held);
        let their_wait = other.join().unwrap();
        assert!(their_wait >= 20_000, "waited {their_wait} us for a lock held 30 ms");
        assert_eq!(waited(), waited_before, "this thread waited for nothing");
        // On a thread that does not translate: not timed.
        let held = m.lock().unwrap();
        let other = {
            let m = m.clone();
            std::thread::spawn(move || {
                *locked(&m, cost) += 1;
                waited()
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(10));
        drop(held);
        assert_eq!(other.join().unwrap(), 0);
        assert_eq!(free(), before);
        translate_here(false);
        assert_eq!(*m.lock().unwrap(), 2);
    }

    /// The same for the read and write sides of a `RwLock`, and a made
    /// thing ([`timed`]) is counted but is not a wait for locks.
    #[test]
    fn rwlocks_and_made_things_are_timed() {
        let rw = std::sync::Arc::new(RwLock::new(0u32));
        let writer = rw.write().unwrap();
        let reader = {
            let rw = rw.clone();
            std::thread::spawn(move || {
                translate_here(true);
                let _r = read_locked(&rw, Cost::Windows);
                waited()
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(writer);
        assert!(reader.join().unwrap() >= 10_000);
        let reading = rw.read().unwrap();
        let writer = {
            let rw = rw.clone();
            std::thread::spawn(move || {
                translate_here(true);
                *write_locked(&rw, Cost::Lock) += 1;
                let before = waited();
                drop(timed(Cost::Staging));
                (before, waited())
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(reading);
        let (before, after) = writer.join().unwrap();
        assert!(before >= 10_000);
        assert_eq!(after, before, "staging is not a wait for a lock");
        assert!(COSTS[Cost::Staging as usize][0].load(Relaxed) >= 1);
        // (The line itself is not taken here: it begins the counts again,
        // under the other test.)
    }
}
