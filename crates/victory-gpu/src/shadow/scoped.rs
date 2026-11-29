//! What a thread remembers of a buffer lookup, kept by the stretch of title
//! memory it concerns (`VICTORY_FOUND_SCOPED=1`), and the buffers a thread
//! found lately, by the stretch where every ask finds them
//! (`VICTORY_RECENT_FIND=1`). Both off unless set; `VICTORY_AB` can flip
//! them while the title runs.
//!
//! Why: one count of changes to the title buffers' map ([`super::BUFFERS`])
//! voided every thread's remembered lookups ([`super::FOUND`]) whenever any
//! buffer came, went or got its copy, and the title's per-draw views lie at
//! new offsets of a few big buffers each draw, which [`super::FOUND`], by
//! the exact ask, missed every time: each such lookup went through the map's
//! lock and a dozen of its nodes (the other tree's profiles while driving:
//! a sixth of the translating threads' time, each).
//!
//! What keeps it right: every change of the map is counted under its write
//! lock, before the change, either in the counts of the 16 MiB stretches it
//! touches ([`changed`], with the switch) or in the one count for all (as
//! before). An answer is remembered with [`stamp`] of its ask, read under
//! the map's read lock, and given only while the stamp is the same, read
//! again after the copy was taken up (a weak reference: one let go is never
//! handed out). A stamp holds the one count for all and, once any stretch
//! was counted, a sum of the counts over the ask's stretches, so an answer
//! remembered with the switch off is voided by a stretch counted with it on
//! and the other way round: flipping it is safe. A recent find is of the
//! stretch from the buffer's start up to the next buffer's start (within the
//! buffer), where no other buffer begins: every ask that lies in it and ends
//! in the buffer finds that buffer first; a buffer that begins there, or one
//! with the same start, or the buffer's going counts that stretch.
//! (Shortcut, as with one count: an ask whose buffer is found past 64 that
//! begin below it is answered with it while those 64 are not changed.)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{BUFFERS_CHANGED, Shadow};

/// A switch that is off unless its variable is `1`; with `VICTORY_AB` naming
/// it (diagnostics builds), on and off while the title runs.
macro_rules! asked_for {
    ($name:literal) => {{
        static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
        let asked = ASKED.get_or_init(|| {
            #[cfg(feature = "diagnostics")]
            if let Some(bit) = crate::ab::bit($name) {
                return Err(bit);
            }
            Ok(std::env::var_os($name).is_some_and(|v| v == "1"))
        });
        match *asked {
            Ok(on) => on,
            #[cfg(feature = "diagnostics")]
            Err(bit) => crate::ab::on(bit),
            #[cfg(not(feature = "diagnostics"))]
            Err(_) => false,
        }
    }};
}

/// Counts of changes by 16 MiB of title memory (a hash of it).
static SCOPES: [AtomicU64; SCOPE_COUNT] = [const { AtomicU64::new(0) }; SCOPE_COUNT];
const SCOPE_COUNT: usize = 4096;
const SCOPE_SHIFT: u32 = 24;
/// Changes counted in [`SCOPES`] since the start; and whether there was one.
static SCOPED_CHANGES: AtomicU64 = AtomicU64::new(0);
static ANY_SCOPED: AtomicBool = AtomicBool::new(false);
/// An ask over more stretches than this is stamped by the counts for all.
const STAMPED_MOST: u64 = 16;
/// A change over more stretches than this is counted in the one for all.
const COUNTED_MOST: u64 = 256;

/// Whether changes are counted by stretch (`VICTORY_FOUND_SCOPED`).
pub(super) fn scoped_on() -> bool {
    #[cfg(test)]
    if TEST_ON.load(Ordering::SeqCst) {
        return true;
    }
    asked_for!("VICTORY_FOUND_SCOPED")
}

/// Tests: both switches on, whatever the environment says.
#[cfg(test)]
static TEST_ON: AtomicBool = AtomicBool::new(false);

/// Whether recent finds are kept (`VICTORY_RECENT_FIND`).
pub(super) fn recent_on() -> bool {
    #[cfg(test)]
    if TEST_ON.load(Ordering::SeqCst) {
        return true;
    }
    asked_for!("VICTORY_RECENT_FIND")
}

/// The stretches `[start, end)` lies in.
fn scopes(start: u64, end: u64) -> std::ops::RangeInclusive<u64> {
    (start >> SCOPE_SHIFT)..=(end.saturating_sub(1).max(start) >> SCOPE_SHIFT)
}

/// What an ask in `[start, end)` finds may change: counted by stretch with
/// the switch (and if not too wide), else in the one count for all. Called
/// under the map's write lock, before the change.
pub(super) fn changed(start: u64, end: u64) {
    let range = scopes(start, end);
    if !scoped_on() || range.end() - range.start() >= COUNTED_MOST {
        BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
        return;
    }
    ANY_SCOPED.store(true, Ordering::SeqCst);
    for s in range {
        SCOPES[s as usize % SCOPE_COUNT].fetch_add(1, Ordering::SeqCst);
    }
    SCOPED_CHANGES.fetch_add(1, Ordering::SeqCst);
}

/// The counts an ask of `[address, address + len)` is answered at.
pub(super) fn stamp(address: u64, len: u64) -> (u64, u64) {
    let global = BUFFERS_CHANGED.load(Ordering::SeqCst);
    // (Until a change was counted by stretch, the one count says all.)
    if !ANY_SCOPED.load(Ordering::SeqCst) {
        return (global, 0);
    }
    let range = scopes(address, address.saturating_add(len.max(1)));
    if range.end() - range.start() >= STAMPED_MOST {
        // Too wide: any change by stretch voids it.
        return (global.wrapping_add(SCOPED_CHANGES.load(Ordering::SeqCst)), u64::MAX);
    }
    let mut sum = 0u64;
    for s in range {
        sum = sum.wrapping_mul(31).wrapping_add(SCOPES[s as usize % SCOPE_COUNT].load(Ordering::SeqCst));
    }
    // (Never the mark of a wide one.)
    (global, sum.min(u64::MAX - 1))
}

/// A buffer found lately: the stretch where every ask finds it (start,
/// reach), the buffer's end, the stamp of the stretch then, the copy.
type Recent = (u64, u64, u64, (u64, u64), std::sync::Weak<Shadow>);

/// How many recent finds a thread keeps.
const RECENT_MOST: usize = 8;

thread_local! {
    static RECENT: std::cell::RefCell<([Option<Recent>; RECENT_MOST], usize)> =
        const { std::cell::RefCell::new(([const { None }; RECENT_MOST], 0)) };
}

/// The buffer a recent find says `[address, end)` is in, if nothing in its
/// stretch changed since.
pub(super) fn recent(address: u64, end: u64) -> Option<Arc<Shadow>> {
    if !recent_on() {
        return None;
    }
    let (start, reach, _, at, weak) = RECENT.with(|r| {
        let r = r.borrow();
        r.0.iter()
            .flatten()
            .find(|(start, reach, buffer_end, _, _)| *start <= address && address < *reach && end <= *buffer_end)
            .cloned()
    })?;
    if stamp(start, reach - start) != at {
        return None;
    }
    let shadow = weak.upgrade()?;
    // As `found`: whoever takes a copy out counts first.
    std::sync::atomic::fence(Ordering::SeqCst);
    (stamp(start, reach - start) == at).then_some(shadow)
}

/// Remembers that `[start, reach)` finds `shadow`, a buffer ending at
/// `buffer_end` (under the map's read lock).
pub(super) fn remember_recent(start: u64, reach: u64, buffer_end: u64, shadow: &Arc<Shadow>) {
    if !recent_on() || reach <= start {
        return;
    }
    let at = stamp(start, reach - start);
    RECENT.with(|r| {
        let mut r = r.borrow_mut();
        // The same stretch again: renewed in place.
        if let Some(slot) = r.0.iter_mut().find(|e| e.as_ref().is_some_and(|e| e.0 == start)) {
            *slot = Some((start, reach, buffer_end, at, Arc::downgrade(shadow)));
            return;
        }
        let next = r.1;
        r.0[next] = Some((start, reach, buffer_end, at, Arc::downgrade(shadow)));
        r.1 = (next + 1) % RECENT_MOST;
    });
}

/// Where every ask finds the buffer at `key` (ending at `end`) in `map`:
/// up to the next buffer's start, within it; `None` if another shares its
/// start.
pub(super) fn reach<V>(map: &std::collections::BTreeMap<(u64, usize), V>, key: (u64, usize), end: u64) -> Option<u64> {
    let mut after = map.range(key..);
    after.next();
    match after.next() {
        Some((next, _)) if next.0 == key.0 => None,
        Some((next, _)) => Some(next.0.min(end)),
        None => Some(end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A change counted by stretch voids the stamps of asks in its
    /// stretches, not of others; one too wide is counted for all.
    #[test]
    fn a_change_voids_only_the_stamps_of_its_stretches() {
        // (Stretches of their own, far from other tests'.)
        let base = 0x7a00_0000_0000u64;
        // Counted by stretch whether or not the switch is set here: the
        // test calls what `changed` does with it on.
        let count = |start: u64, end: u64| {
            ANY_SCOPED.store(true, Ordering::SeqCst);
            for s in scopes(start, end) {
                SCOPES[s as usize % SCOPE_COUNT].fetch_add(1, Ordering::SeqCst);
            }
            SCOPED_CHANGES.fetch_add(1, Ordering::SeqCst);
        };
        ANY_SCOPED.store(true, Ordering::SeqCst);
        let near = stamp(base + 0x100, 0x40);
        let far = stamp(base + (64 << 24), 0x40);
        let wide = stamp(base, 1 << 30);
        assert_eq!(wide.1, u64::MAX);
        count(base, base + 0x1000);
        assert_ne!(stamp(base + 0x100, 0x40).1, near.1);
        // (Another test's change may have moved the one for all, not this.)
        assert_eq!(stamp(base + (64 << 24), 0x40).1, far.1);
        assert_ne!(stamp(base, 1 << 30), wide, "a wide ask is voided by any");
        // An ask over two stretches sees a change in either.
        let across = stamp(base + (1 << 24) - 0x10, 0x20);
        count(base + (1 << 24), base + (1 << 24) + 8);
        assert_ne!(stamp(base + (1 << 24) - 0x10, 0x20), across);
    }

    /// With both switches, lookups answer what the map holds as buffers
    /// come and go: an inner buffer made after an outer one was found is
    /// found in its stretch, the outer one around it, and the outer one
    /// again once the inner one is let go.
    #[test]
    fn lookups_remembered_by_stretch_follow_the_map() {
        if crate::host::host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        TEST_ON.store(true, Ordering::SeqCst);
        // Memory of our own, never freed, named as title buffers by numbers
        // of our own.
        let base = Box::leak(vec![0u8; 1 << 20].into_boxed_slice()).as_ptr() as u64;
        let (outer_id, inner_id) = (0x7e5c_0001usize, 0x7e5c_0002usize);
        super::super::register(outer_id, base, 1 << 20);
        let outer = super::super::find(base + 0x100, 64).expect("a copy");
        let same = |a: &Option<Arc<Shadow>>, b: &Arc<Shadow>| a.as_ref().is_some_and(|a| Arc::ptr_eq(a, b));
        // Asked again, and elsewhere in its stretch (a recent find).
        assert!(same(&super::super::find(base + 0x100, 64), &outer));
        assert!(same(&super::super::find(base + 0x9100, 64), &outer));
        // An inner buffer comes: asks in it find it.
        super::super::register(inner_id, base + 0x8000, 0x1000);
        let inner = super::super::find(base + 0x8100, 64).expect("a copy");
        assert!(!Arc::ptr_eq(&inner, &outer));
        assert!(same(&super::super::find(base + 0x200, 64), &outer));
        // Asked again in it: the inner one, from what the thread remembers.
        assert!(same(&super::super::find(base + 0x8100, 64), &inner));
        assert!(same(&super::super::find(base + 0x8200, 64), &inner));
        // Gone: the outer one again.
        super::super::unregister(inner_id, base + 0x8000);
        assert!(same(&super::super::find(base + 0x8100, 64), &outer));
        assert!(same(&super::super::find(base + 0x8200, 64), &outer));
        super::super::unregister(outer_id, base);
        TEST_ON.store(false, Ordering::SeqCst);
    }

    /// The stretch where a buffer is found: to the next start, within the
    /// buffer; none if another buffer shares its start.
    #[test]
    fn a_buffers_reach_ends_at_the_next_start() {
        let mut map = std::collections::BTreeMap::new();
        map.insert((0x1000u64, 1usize), ());
        map.insert((0x1800, 2), ());
        map.insert((0x4000, 3), ());
        map.insert((0x4000, 4), ());
        assert_eq!(reach(&map, (0x1000, 1), 0x3000), Some(0x1800));
        assert_eq!(reach(&map, (0x1800, 2), 0x2000), Some(0x2000), "within the buffer");
        assert_eq!(reach(&map, (0x4000, 3), 0x5000), None, "another shares its start");
        assert_eq!(reach(&map, (0x4000, 4), 0x5000), Some(0x5000), "the last");
    }
}
