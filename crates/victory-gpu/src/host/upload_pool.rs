//! The upload buffers lists hold ([`HostList::upload`]) kept for the next
//! list once their list is done with them (`VICTORY_UPLOAD_POOL_MB=<n>`: at
//! most n MB of them kept idle; unset or 0: none kept, every upload buffer
//! made anew and freed with its list, as before; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_UPLOAD_POOL_MB`, which runs it at 48 MB where the
//! variable gives no number).
//!
//! Without it every upload a list asks for is a committed buffer of its own:
//! with card steps at stage 2 a shared buffer, made not resident, made
//! resident and waited for until the card has it mapped, on whichever
//! thread asks (mostly the translators). Standing in the city that is some
//! 94 new shared buffers a second, 1.5 ms a frame in `MakeResident` and
//! 1.2 ms waiting for mappings over all threads, the longest single wait
//! 41.5 ms (`target\diag1.log`).
//!
//! A buffer comes back to the pool exactly when it was freed before: when
//! the list's held work ([`Deferred`]) goes, which is at the list's reset
//! (only after every submission of it has run, [`HostList::reset`]), when
//! card steps' own list has landed ([`card_steps::Taken::landed`]), or when
//! the list itself goes. The scratch chunks have shared that point since
//! `VICTORY_SCRATCH_POOL` ([`give_chunks`]). One more guard: a buffer is kept
//! only while nothing but the pool holds it (its reference count is one), so
//! one a caller still names somewhere is freed as before, never handed out
//! again.
//!
//! The pool's bound is fixed: no rule about commit switches it on or off,
//! since on this PC commit is short all through play and such a rule would
//! keep it off for good. Buffers are made in size classes ([`class`]): at
//! least 64 KiB (what a committed buffer takes anyway), then steps of a
//! sixteenth of the power of two above the ask (64 KiB at least), so a
//! buffer is at most an eighth or 64 KiB bigger than asked and a small ask never takes a big buffer. One
//! larger than a quarter of the cap is not kept.
//!
//! With it, one wait for mappings also covers every caller whose memory was
//! made before that wait was sent (`VICTORY_MAPPED_SHARED`; follows the pool
//! unless set to 0 or 1): threads stood in a line in [`mapped`], each for
//! its own round trip, when a single one covers all of them.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use super::{ALIVE, Deferred, Host, HostList, card_steps, name};

/// The cap in bytes now; 0: off.
fn cap() -> u64 {
    #[cfg(test)]
    {
        let forced = FORCED.load(Relaxed);
        if forced != 0 {
            return forced;
        }
    }
    static MB: OnceLock<u64> = OnceLock::new();
    let mb = *MB.get_or_init(|| parse_mb(std::env::var("VICTORY_UPLOAD_POOL_MB").ok().as_deref()));
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_UPLOAD_POOL_MB") {
        return if on { if mb == 0 { AB_MB << 20 } else { mb << 20 } } else { 0 };
    }
    mb << 20
}

/// The cap a phase of `VICTORY_AB` runs with where the variable gives none.
#[cfg(feature = "diagnostics")]
const AB_MB: u64 = 48;

/// `VICTORY_UPLOAD_POOL_MB`'s text: megabytes, 0 when unset or not a number.
fn parse_mb(text: Option<&str>) -> u64 {
    text.and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0).min(4096)
}

/// Whether lists take their upload buffers from the pool now.
pub(super) fn on() -> bool {
    cap() != 0
}

#[cfg(test)]
static FORCED: AtomicU64 = AtomicU64::new(0);

/// The size a buffer asked for with `size` bytes is made with.
fn class(size: u64) -> u64 {
    const LEAST: u64 = 64 << 10;
    let size = size.max(1);
    if size <= LEAST {
        return LEAST;
    }
    // (The power of two above is under twice the ask: a sixteenth of it is
    // under an eighth of the ask.)
    let step = (size.next_power_of_two() / 16).max(LEAST);
    size.next_multiple_of(step)
}

/// Kept things of a few kinds and size classes, the bytes of them, and a
/// bound on those bytes.
struct Pool<T> {
    /// (The thing, its kind, its class.)
    kept: Vec<(T, bool, u64)>,
    bytes: u64,
}

impl<T> Pool<T> {
    const fn new() -> Self {
        Pool { kept: Vec::new(), bytes: 0 }
    }

    /// The one of that kind and class given back last.
    fn take(&mut self, kind: bool, class: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, k, c)| *k == kind && *c == class)?;
        self.bytes -= class;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` under `cap` bytes, the oldest going first to make room;
    /// what is not kept comes back, with what went for it.
    fn give(&mut self, thing: T, kind: bool, class: u64, cap: u64) -> Vec<T> {
        if class > cap / 4 {
            return vec![thing];
        }
        let mut gone = Vec::new();
        while self.bytes + class > cap && !self.kept.is_empty() {
            let (old, _, c) = self.kept.remove(0);
            self.bytes -= c;
            gone.push(old);
        }
        self.bytes += class;
        self.kept.push((thing, kind, class));
        gone
    }

    /// Everything kept goes, down to `cap` bytes.
    fn trim(&mut self, cap: u64) -> Vec<T> {
        let mut gone = Vec::new();
        while self.bytes > cap && !self.kept.is_empty() {
            let (old, _, c) = self.kept.remove(0);
            self.bytes -= c;
            gone.push(old);
        }
        gone
    }
}

/// A buffer of the pool's and its persistent mapping.
pub(super) struct Held {
    buffer: ID3D12Resource,
    data: usize,
    /// Shared (card steps at stage 2) or upload memory.
    shared: bool,
    class: u64,
}

// SAFETY: a free-threaded D3D12 resource and its persistent mapping, written
// only by the list that holds it.
unsafe impl Send for Held {}

static POOL: Mutex<Pool<Held>> = Mutex::new(Pool::new());

/// Since the last line: buffers taken from the pool, made new, given back and
/// kept, given back and freed (no room, too big, or named elsewhere).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Buffers and bytes idle in the pool now.
static IDLE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`HostList::upload`] with the pool on: a buffer of `size` bytes or more,
/// mapped, held by `list` until its held work goes.
pub(super) fn upload(list: &HostList, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    // With card steps the card may be the one that fills it.
    let shared = card_steps::stage() > 1;
    let class = class(size);
    let taken = POOL.lock().unwrap_or_else(|e| e.into_inner()).take(shared, class);
    let (buffer, data) = match taken {
        Some(held) => {
            COUNTS[0].fetch_add(1, Relaxed);
            IDLE[0].fetch_sub(1, Relaxed);
            IDLE[1].fetch_sub(class, Relaxed);
            (held.buffer, held.data as *mut u8)
        }
        None => {
            COUNTS[1].fetch_add(1, Relaxed);
            if shared { host.shared_buffer(class)? } else { host.upload_buffer(class)? }
        }
    };
    name(&buffer, || format!("list upload {size:#x}"));
    let mut deferred = list.deferred();
    ALIVE[6].fetch_add(1, Relaxed);
    ALIVE[7].fetch_add(class, Relaxed);
    deferred.pooled.push(Held {
        buffer: buffer.clone(),
        data: data as usize,
        shared,
        class,
    });
    Some((buffer, data))
}

/// A list's held work goes (its submissions have all run): its buffers come
/// back to the pool. The steps go first, since a fill done on the card names
/// its buffer too.
pub(super) fn give_back(deferred: &mut Deferred) {
    deferred.copies.clear();
    let pooled = std::mem::take(&mut deferred.pooled);
    let cap = cap();
    let mut freed = Vec::new();
    {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        for held in pooled {
            ALIVE[6].fetch_sub(1, Relaxed);
            ALIVE[7].fetch_sub(held.class, Relaxed);
            // Off now, too big to keep, or named elsewhere: freed as before.
            if cap == 0 || held.class > cap / 4 || references(&held.buffer) != 1 {
                COUNTS[3].fetch_add(1, Relaxed);
                freed.push(held);
                continue;
            }
            let (kind, class) = (held.shared, held.class);
            // Kept; what goes are idle ones, the oldest, for room.
            let gone = pool.give(held, kind, class, cap);
            COUNTS[2].fetch_add(1, Relaxed);
            IDLE[0].fetch_add(1, Relaxed);
            IDLE[1].fetch_add(class, Relaxed);
            for g in &gone {
                COUNTS[3].fetch_add(1, Relaxed);
                IDLE[0].fetch_sub(1, Relaxed);
                IDLE[1].fetch_sub(g.class, Relaxed);
            }
            freed.extend(gone);
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// Lets go of every buffer kept idle (the system is short of memory).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn trim() {
    let gone = POOL.lock().unwrap_or_else(|e| e.into_inner()).trim(0);
    for g in &gone {
        IDLE[0].fetch_sub(1, Relaxed);
        IDLE[1].fetch_sub(g.class, Relaxed);
    }
    drop(gone);
}

/// The references to `buffer` (ours among them).
fn references(buffer: &ID3D12Resource) -> u32 {
    // SAFETY: a live resource: one reference taken and given back at once;
    // the count AddRef returns is the one after it.
    unsafe {
        let unknown = &Interface::vtable(buffer).base__.base__.base__.base__;
        let after = (unknown.AddRef)(buffer.as_raw());
        (unknown.Release)(buffer.as_raw());
        after - 1
    }
}

/// The pool's line, per frame (only while it is on).
pub(super) fn line(frames: f64) {
    let [taken, made, kept, freed] = [0, 1, 2, 3].map(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    if !on() && taken + made + kept + freed == 0.0 {
        return;
    }
    tracing::info!(
        "list upload buffers per frame (VICTORY_UPLOAD_POOL_MB={}): {taken:.1} taken from the pool, {made:.1} made new; \
         {kept:.1} given back and kept, {freed:.1} freed (no room, too big or named elsewhere); idle now {} buffers {:.1} MB; \
         mapping waits covered by another's (VICTORY_MAPPED_SHARED): {} since the start",
        cap() >> 20,
        IDLE[0].load(Relaxed),
        IDLE[1].load(Relaxed) as f64 / 1048576.0,
        COVERED_BY_OTHER.load(Relaxed),
    );
}

/// Whether one wait in [`mapped`] covers every caller whose memory was made
/// before it was sent: `VICTORY_MAPPED_SHARED=1` or `0`; unset, it follows
/// the pool (and its phase of `VICTORY_AB`).
fn mapped_shared() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_MAPPED_SHARED") {
        return on;
    }
    static SET: OnceLock<Option<bool>> = OnceLock::new();
    let set = *SET.get_or_init(|| match std::env::var("VICTORY_MAPPED_SHARED").ok().as_deref().map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    });
    set.unwrap_or_else(on)
}

/// Tickets taken by callers of [`mapped`], and the last ticket a finished
/// wait is known to cover.
static TICKETS: AtomicU64 = AtomicU64::new(0);
static COVERED: AtomicU64 = AtomicU64::new(0);
static COVERED_BY_OTHER: AtomicU64 = AtomicU64::new(0);

/// A caller of [`mapped`] (whose memory is made) takes a ticket before it
/// waits for the lock; 0 when waits are not shared.
pub(super) fn ticket() -> u64 {
    if !mapped_shared() {
        return 0;
    }
    TICKETS.fetch_add(1, Ordering::SeqCst) + 1
}

/// Under the lock of [`mapped`]: whether a wait that has finished covers
/// `ticket` (memory made before the copy of that wait was sent).
pub(super) fn covered(ticket: u64) -> bool {
    let covered = ticket != 0 && COVERED.load(Ordering::SeqCst) >= ticket;
    if covered {
        COVERED_BY_OTHER.fetch_add(1, Relaxed);
    }
    covered
}

/// Under the lock, before the copy is sent: every ticket taken so far is
/// covered by the wait about to be sent.
pub(super) fn covers() -> u64 {
    TICKETS.load(Ordering::SeqCst)
}

/// The wait for `covers` has finished.
pub(super) fn waited(covers: u64) {
    COVERED.fetch_max(covers, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_megabytes_and_is_off_unless_a_number() {
        assert_eq!(parse_mb(None), 0);
        assert_eq!(parse_mb(Some("")), 0);
        assert_eq!(parse_mb(Some("0")), 0);
        assert_eq!(parse_mb(Some(" 48 ")), 48);
        assert_eq!(parse_mb(Some("on")), 0);
    }

    #[test]
    fn classes_are_at_most_an_eighth_over_and_never_under() {
        assert_eq!(class(1), 64 << 10);
        assert_eq!(class(100), 64 << 10);
        assert_eq!(class(64 << 10), 64 << 10);
        assert_eq!(class((64 << 10) + 1), 128 << 10);
        for size in (1..2000u64).map(|i| i * 4099 + i * i * 37) {
            let c = class(size);
            assert!(c >= size, "{size}: {c}");
            assert!(c <= (64 << 10).max(size + size / 8 + (64 << 10)), "{size}: {c}");
            if size > 512 << 10 {
                assert!(c - size <= size / 8, "{size}: {c}");
            }
        }
        // A small ask never takes a big buffer's class.
        assert_ne!(class(4096), class(4 << 20));
    }

    #[test]
    fn the_pool_keeps_by_kind_and_class_under_its_cap() {
        let mut pool: Pool<u32> = Pool::new();
        let cap = 1 << 20;
        // Too big for a quarter of the cap: not kept.
        assert_eq!(pool.give(1, true, 512 << 10, cap), vec![1]);
        assert!(pool.give(2, true, 256 << 10, cap).is_empty());
        assert!(pool.give(3, false, 256 << 10, cap).is_empty());
        assert!(pool.give(4, true, 128 << 10, cap).is_empty());
        assert!(pool.give(5, true, 256 << 10, cap).is_empty());
        assert_eq!(pool.bytes, 896 << 10);
        // The oldest go for room.
        assert_eq!(pool.give(6, true, 256 << 10, cap), vec![2]);
        assert!(pool.bytes <= cap);
        // Kind and class must both match; the last given comes first.
        assert_eq!(pool.take(true, 64 << 10), None);
        assert_eq!(pool.take(false, 256 << 10), Some(3));
        assert_eq!(pool.take(false, 256 << 10), None);
        assert_eq!(pool.take(true, 256 << 10), Some(6));
        assert_eq!(pool.take(true, 256 << 10), Some(5));
        assert_eq!(pool.trim(0), vec![4]);
        assert_eq!(pool.bytes, 0);
    }

    /// On the card: a buffer comes back only when its list's held work goes,
    /// and not while anything else names it.
    #[test]
    fn a_buffer_is_handed_out_again_only_after_its_list_let_it_go() {
        let Some(host) = super::super::host() else {
            return;
        };
        FORCED.store(8 << 20, Relaxed);
        let raw = |b: &ID3D12Resource| b.as_raw() as usize;
        let first = host.new_list().unwrap();
        let (a, data) = upload(&first, host, 1000).unwrap();
        assert!(!data.is_null());
        let a_raw = raw(&a);
        drop(a);
        // While the first list holds it, another list gets another buffer.
        let second = host.new_list().unwrap();
        let (b, _) = upload(&second, host, 1000).unwrap();
        assert_ne!(raw(&b), a_raw);
        let b_raw = raw(&b);
        // The first list's work goes: its buffer is taken again by an ask of
        // the same class.
        drop(first);
        let third = host.new_list().unwrap();
        let (c, _) = upload(&third, host, 60 << 10).unwrap();
        assert_eq!(raw(&c), a_raw);
        // A buffer still named elsewhere when its list goes is not kept.
        drop(second);
        let fourth = host.new_list().unwrap();
        let (d, _) = upload(&fourth, host, 1000).unwrap();
        assert_ne!(raw(&d), b_raw, "b was still named by the test");
        drop(b);
        // A bigger class does not take a small buffer; its own class does.
        drop(c);
        drop(third);
        let (e, _) = upload(&fourth, host, 1 << 20).unwrap();
        assert_ne!(raw(&e), a_raw);
        let (f, _) = upload(&fourth, host, 64 << 10).unwrap();
        assert_eq!(raw(&f), a_raw);
        drop((d, e, f, fourth));
        trim();
        FORCED.store(0, Relaxed);
    }

    #[test]
    fn a_wait_covers_only_tickets_taken_before_it_was_sent() {
        // (The counters are the process's; read relative to now.)
        let before = TICKETS.fetch_add(1, Ordering::SeqCst) + 1;
        let covers = covers();
        let after = TICKETS.fetch_add(1, Ordering::SeqCst) + 1;
        waited(covers);
        assert!(covered(before));
        assert!(!covered(after));
        assert!(!covered(0));
    }
}
