//! Descriptor writes of many slots made in one burst (`VICTORY_DESC_BATCH=1`,
//! off unless set; A/B-able), and null descriptors copied from ones made
//! once (`VICTORY_DESC_NULLS=1`, off unless set; A/B-able). Ported from the
//! "VIctory Native" line, which adapted it from another fork's batch stage
//! and cached nulls; fitted here to this layer's slots, kept slots and
//! retirements.
//!
//! Why: every descriptor of ours is made in a slot the card does not see and
//! copied whole into the shader-visible heap ([`super::staged`]). That heap
//! is write-combined memory, and x86 drains the write-combining buffers at
//! each locked instruction; the heaps' records let go of a slot lock (and
//! store atomics) after every copy. On the RX 9070 XT's driver (test
//! `descriptor_call_costs`, 2026-11-30): a copy with a locked instruction
//! after it 148 to 155 ns; a burst of 32 copies in one `CopyDescriptors`
//! call with one locked instruction after it 18 to 26 ns each. The heaps'
//! records spent 4.1 ms a frame "making" some 36,000 slot writes, and the
//! submitting thread waits for them.
//!
//! So while a burst is open on a thread ([`slots`]: a job of the heaps'
//! records), descriptors are made in slots of the thread's own ([`Stage`], 64
//! of them, handed out in turn by `super::staged`), and `super::HostHeap::copy_to`
//! notes the copy instead of making it ([`defer`]); the burst's end
//! ([`flush`]) makes all of them with one call, then sets the slots' "made"
//! marks ([`quick`]), then retires what the slots showed before ([`retire_later`]),
//! then lets go of the slot locks.
//!
//! Correctness: a slot's lock ([`super::Made`]) is let go only after what was
//! written under it is in the visible heap, as before: the burst keeps the
//! locks of the slots it wrote to its end ([`Held`]), at most [`HOLD_MOST`].
//! A thread that keeps some takes another slot lock only if it is free; else
//! the burst ends first (its locks let go) and it waits as before with none
//! kept ([`lock`]): no two threads wait for each other over slot locks. A
//! slot lock of another heap is let go at once, with the burst written
//! first. A slot written twice in one burst ends it before the second write.
//! A write into the visible heap that does not go by `copy_to` ends the
//! burst first ([`before_direct`]). The burst is written when its scope ends
//! whatever the switch says by then, so a flip of `VICTORY_AB` mid-burst
//! loses nothing: the hooks look only at whether a burst is open on their
//! thread.
//!
//! Lock order (the risk of keeping locks is a hang): the only locks any
//! thread holds while it waits for a slot lock are `SHADER_HEAPS` (shared),
//! a heap's `pending` (at its making) and `buffer_sweep` (the buffer pass);
//! none of those is taken under a slot lock by the heaps' records. Every
//! other lock taken under a slot lock (`placed`, `textures`, `WAITING`,
//! `NEW_PENDING`, `FLIPS`, the kept-slot map, a slot's `kept`, the views'
//! table, the textures' tables, the retirements) is let go by its holders
//! before they take a slot lock, and nothing under a slot lock waits for
//! another thread to finish something.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, TryLockError};

use windows::Win32::Graphics::Direct3D12::*;

use super::{HostHeap, Made};
use crate::host::host;

#[cfg(test)]
thread_local! {
    /// The switches as a test sets them for its thread.
    static TEST_ON: Cell<Option<bool>> = const { Cell::new(None) };
    static TEST_NULLS: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether bursts are begun now (`VICTORY_DESC_BATCH=1`; A/B-able: a burst
/// begun is written at its end whatever this says by then).
fn wanted() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_DESC_BATCH") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DESC_BATCH").is_some_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_DESC_BATCH=1: the heaps' records write their slots' descriptors in bursts");
        }
        on
    })
}

/// Slots of a thread's stage (a bit each in [`Batch::waiting`]).
const CAP: u32 = 64;

/// Slots whose locks a burst keeps at most before it ends.
const HOLD_MOST: usize = 32;

/// A thread's slots to make descriptors in while a burst is open, in a heap
/// the card does not see: 64 descriptors, a few KB of the PC's memory and
/// none of the card's.
struct Stage {
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
}

impl Stage {
    fn new() -> Option<Stage> {
        let host = host()?;
        // SAFETY: plain object creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: CAP,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .inspect_err(|e| tracing::warn!(error = %e, "no stage for descriptor writes in bursts: written one by one"))
                .ok()?;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            Some(Stage { _heap: heap, start, step })
        }
    }

    fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < CAP);
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

/// A thread's open burst.
struct Batch {
    /// Open scopes ([`Scope`]).
    depth: u32,
    /// The [`Made`] whose slot locks the burst keeps.
    holder: usize,
    /// Made on first use; `None` inside: none could be made.
    stage: Option<Option<Stage>>,
    /// The stage slots `super::staged` hands out now (0: views, 1: raw
    /// twins), not yet copied from.
    cur: [u32; 2],
    /// The stage slots waiting to be copied from (a bit each).
    waiting: u64,
    /// The copies waiting: into `to` from the stage slots `from`.
    to: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    from: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// Slots' "made" marks waiting: the mark, its value.
    quick: Vec<(usize, u64)>,
    /// What slots of the burst showed before, retired once their new
    /// descriptors are in.
    retire: Vec<ID3D12Resource>,
    /// Slot locks kept to the end.
    guards: Vec<MutexGuard<'static, ()>>,
}

impl Batch {
    const fn new() -> Batch {
        Batch {
            depth: 0,
            holder: 0,
            stage: None,
            cur: [0, 1],
            waiting: 0,
            to: Vec::new(),
            from: Vec::new(),
            quick: Vec::new(),
            retire: Vec::new(),
            guards: Vec::new(),
        }
    }

    /// A stage slot not handed out and not waiting to be copied from.
    fn take(&self) -> Option<u32> {
        let taken = self.waiting | 1 << self.cur[0] | 1 << self.cur[1];
        let free = (!taken).trailing_zeros();
        (free < CAP).then_some(free)
    }

    fn handle(&self, which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let stage = self.stage.as_ref()?.as_ref()?;
        Some(stage.slot(self.cur[which as usize & 1]))
    }
}

thread_local! {
    /// Whether a burst is open on this thread (read first by every hook).
    static OPEN: Cell<bool> = const { Cell::new(false) };
    /// Whether it keeps slot locks now.
    static KEEPING: Cell<bool> = const { Cell::new(false) };
    static BATCH: RefCell<Batch> = const { RefCell::new(Batch::new()) };
}

/// Since the last line: bursts written, descriptors written in them, their
/// nanoseconds; bursts ended early at a slot lock held elsewhere, with the
/// stage full, at a slot written twice, at a write past the burst; slot
/// locks kept to a burst's end; nulls copied from [`nulls`].
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const BURSTS: usize = 0;
const WRITTEN: usize = 1;
const NANOS: usize = 2;
const AT_LOCK: usize = 3;
const FULL: usize = 4;
const TWICE: usize = 5;
const DIRECT: usize = 6;
const KEPT: usize = 7;
const NULLS: usize = 8;

fn tally(at: usize, n: u64) {
    STATS[at].fetch_add(n, Relaxed);
}

/// An open burst; it is written when this goes.
#[must_use]
pub(crate) struct Scope<'a> {
    open: bool,
    _heap: std::marker::PhantomData<&'a HostHeap>,
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        if self.open {
            end();
        }
    }
}

/// A burst over title slots of `heap` made one after another (a job of the
/// heaps' records, `crate::descriptor::sync_heaps`): their locks are kept to
/// its end. Only for a stretch that waits for no other thread.
pub(crate) fn slots(heap: &HostHeap) -> Scope<'_> {
    begin(std::ptr::from_ref(&heap.made) as usize)
}

fn begin<'a>(holder: usize) -> Scope<'a> {
    let closed = Scope { open: false, _heap: std::marker::PhantomData };
    // (One inside another goes on with the outer one, on or off.)
    if !OPEN.get() && !wanted() {
        return closed;
    }
    let open = BATCH
        .try_with(|b| {
            let mut b = b.borrow_mut();
            if b.depth > 0 {
                b.depth += 1;
                return true;
            }
            if b.stage.get_or_insert_with(Stage::new).is_none() {
                return false;
            }
            b.depth = 1;
            b.holder = holder;
            b.cur = [0, 1];
            b.waiting = 0;
            true
        })
        .unwrap_or(false);
    if open {
        OPEN.set(true);
    }
    Scope { open, _heap: std::marker::PhantomData }
}

fn end() {
    let last = BATCH.with_borrow_mut(|b| {
        b.depth -= 1;
        b.depth == 0
    });
    if last {
        flush();
        OPEN.set(false);
    }
}

/// Writes what waits: the descriptors in one call, the "made" marks, the
/// retirements, then lets go of the slot locks kept.
fn flush() {
    let (retire, guards) = BATCH.with_borrow_mut(|b| {
        let n = b.to.len();
        if n > 0
            && let Some(host) = host()
        {
            let began = std::time::Instant::now();
            // SAFETY: slots of our heaps from slots of this thread's stage
            // the card does not see, one descriptor each.
            unsafe {
                host.device.CopyDescriptors(
                    n as u32,
                    b.to.as_ptr(),
                    None,
                    n as u32,
                    b.from.as_ptr(),
                    None,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
            tally(BURSTS, 1);
            tally(WRITTEN, n as u64);
            tally(NANOS, began.elapsed().as_nanos() as u64);
        }
        for &(mark, key) in &b.quick {
            // SAFETY: a mark of a heap a burst's scope borrows (marks are
            // put in only while one is open, under the slot's lock).
            unsafe { &*(mark as *const AtomicU64) }.store(key, std::sync::atomic::Ordering::Release);
        }
        b.to.clear();
        b.from.clear();
        b.quick.clear();
        b.waiting = 0;
        (std::mem::take(&mut b.retire), std::mem::take(&mut b.guards))
    });
    // (Outside the burst's cell: nothing here comes back to it.)
    for old in retire {
        crate::host::retire_resource(old);
    }
    // The slots' locks last.
    drop(guards);
    KEEPING.set(false);
}

/// The stage slot to make a descriptor in (`which`: 0 a view, 1 a raw
/// twin), while a burst is open (`super::staged`).
#[inline]
pub(super) fn staged(which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    if !OPEN.get() {
        return None;
    }
    BATCH.with_borrow(|b| b.handle(which))
}

/// The descriptor made in the stage slot `which` hands out goes to `to` at
/// the burst's end (`super::HostHeap::copy_to`); false: no burst is open.
#[inline]
pub(super) fn defer(to: D3D12_CPU_DESCRIPTOR_HANDLE, which: u32) -> bool {
    if !OPEN.get() {
        return false;
    }
    let which = which as usize & 1;
    let again = BATCH.with_borrow(|b| b.to.iter().any(|t| t.ptr == to.ptr));
    if again {
        tally(TWICE, 1);
        flush();
    }
    let full = BATCH.with_borrow_mut(|b| {
        let from = b.handle(which as u32)?;
        b.to.push(to);
        b.from.push(from);
        b.waiting |= 1 << b.cur[which];
        Some(match b.take() {
            Some(next) => {
                b.cur[which] = next;
                false
            }
            None => true,
        })
    });
    let Some(full) = full else {
        return false; // (no stage: copied at once)
    };
    if full {
        // (Copied from at the flush: free again, handed out as it is.)
        tally(FULL, 1);
        flush();
    }
    true
}

/// A slot's "made" mark `mark` becomes `key` (`super::HostHeap::quick_is`):
/// a mark is set at the burst's end, after the descriptor; cleared at once
/// (and one waiting for it dropped). False: no burst is open, or 0: the
/// caller stores it.
#[inline]
pub(super) fn quick(mark: &AtomicU64, key: u64) -> bool {
    if !OPEN.get() {
        return false;
    }
    let at = std::ptr::from_ref(mark) as usize;
    BATCH.with_borrow_mut(|b| {
        b.quick.retain(|&(m, _)| m != at);
        if key != 0 {
            b.quick.push((at, key));
        }
    });
    key != 0
}

/// What a slot showed before its write (`super::HostHeap::keep`) is retired
/// at the burst's end, once the slot's new descriptor is in; given back
/// when no burst is open (the caller retires it now).
#[inline]
pub(super) fn retire_later(old: ID3D12Resource) -> Option<ID3D12Resource> {
    if !OPEN.get() {
        return Some(old);
    }
    BATCH.with_borrow_mut(|b| b.retire.push(old));
    None
}

/// A write into the visible heap that does not go by `copy_to` is about to
/// be made: what waits goes in first, so that it cannot land over it.
#[inline]
pub(super) fn before_direct() {
    if OPEN.get() {
        tally(DIRECT, 1);
        flush();
    }
}

/// A slot lock of [`Made`] (`super::Made::lock`), kept to the end of a burst
/// over that heap's slots when let go (see [`slots`]).
pub(crate) struct Held<'a> {
    guard: Option<MutexGuard<'a, ()>>,
    made: usize,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else { return };
        if !OPEN.get() {
            return;
        }
        let keep = BATCH.with_borrow(|b| b.holder == self.made);
        if !keep {
            // What was written under it goes in before it is let go.
            flush();
            drop(guard);
            return;
        }
        // SAFETY: only the lifetime changes. The lock is one of the heap a
        // [`slots`] scope borrows, and it is let go at the latest when that
        // scope ends ([`flush`]), on this thread.
        let guard: MutexGuard<'static, ()> = unsafe { std::mem::transmute::<MutexGuard<'_, ()>, MutexGuard<'static, ()>>(guard) };
        let many = BATCH.with_borrow_mut(|b| {
            b.guards.push(guard);
            b.guards.len() >= HOLD_MOST
        });
        KEEPING.set(true);
        tally(KEPT, 1);
        if many {
            flush();
        }
    }
}

/// Takes the slot lock `lock` of `made`: while this thread keeps others (a
/// burst), only if it is free; else the burst ends first, and the lock is
/// waited for with none kept.
#[inline]
pub(super) fn lock<'a>(lock: &'a Mutex<()>, made: &Made) -> Held<'a> {
    let made = std::ptr::from_ref(made) as usize;
    if KEEPING.get() {
        match lock.try_lock() {
            Ok(guard) => return Held { guard: Some(guard), made },
            Err(TryLockError::Poisoned(e)) => return Held { guard: Some(e.into_inner()), made },
            Err(TryLockError::WouldBlock) => {
                tally(AT_LOCK, 1);
                flush();
            }
        }
    }
    Held { guard: Some(crate::list::thin::locked(lock, crate::list::thin::Cost::Slot)), made }
}

/// For the heaps' records' line, per frame over `frames`: nothing while
/// neither switch is on.
pub(crate) fn line(frames: f64) -> String {
    if frames <= 0.0 {
        return String::new();
    }
    let s = STATS.each_ref().map(|s| s.swap(0, Relaxed) as f64);
    if s.iter().all(|&n| n == 0.0) {
        return String::new();
    }
    let per = |at: usize| s[at] / frames;
    let each = if s[BURSTS] > 0.0 { s[WRITTEN] / s[BURSTS] } else { 0.0 };
    let ns = if s[WRITTEN] > 0.0 { s[NANOS] / s[WRITTEN] } else { 0.0 };
    format!(
        "; descriptor writes in bursts (VICTORY_DESC_BATCH): {:.0} bursts, {:.0} descriptors ({each:.1} a burst, {ns:.1} ns each), \
         {:.0} slot locks kept to a burst's end, bursts ended early {:.1} at a slot lock held elsewhere, {:.1} with the stage full, \
         {:.1} at a slot written twice, {:.1} at a write past them; nulls copied (VICTORY_DESC_NULLS) {:.0}",
        per(BURSTS),
        per(WRITTEN),
        per(KEPT),
        per(AT_LOCK),
        per(FULL),
        per(TWICE),
        per(DIRECT),
        per(NULLS),
    )
}

/// Whether null descriptors are copied from ones made once, of each kind
/// `super::null_for` makes, rather than made each time
/// (`VICTORY_DESC_NULLS=1`, off unless set; A/B-able: either way the slot
/// holds the same bytes).
///
/// The heaps' records make thousands of slots a frame that show no view, each
/// a null view made and copied in, and as many raw twins made null again: a
/// null made is 64 ns on the RX 9070 XT's driver against 13 for a copy
/// between slots the card does not see. Copied, the bytes are the driver's
/// own null of that kind (test `cached_nulls_are_the_nulls_made_in_place`).
pub(super) fn nulls_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NULLS.get() {
        return on;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_DESC_NULLS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DESC_NULLS").is_some_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_DESC_NULLS=1: null descriptors are copied from ones made once");
        }
        on
    })
}

/// The kinds of null descriptor `super::null_for` makes: index in [`Nulls`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Null {
    /// `null_view`: a 2D texture view.
    View,
    /// `null_buffer_view`: a raw buffer view.
    Buffer,
    /// A constant buffer view of nothing.
    Constant,
    /// `null_like`: a texture view of the title's dimension (2 to 10).
    Like(u32),
    /// An unordered access view of a buffer.
    UnorderedBuffer,
    /// An unordered access view of a texture (`null_uav_desc`'s dimension).
    Unordered(i32),
}

/// Kinds of [`Null`].
const NULL_KINDS: u32 = 18;

impl Null {
    fn at(self) -> Option<u32> {
        Some(match self {
            Null::View => 0,
            Null::Buffer => 1,
            Null::Constant => 2,
            Null::Like(d @ 2..=10) => 3 + d - 2,
            Null::Like(_) => return None,
            Null::UnorderedBuffer => 12,
            Null::Unordered(d) => match D3D12_UAV_DIMENSION(d) {
                D3D12_UAV_DIMENSION_TEXTURE1D => 13,
                D3D12_UAV_DIMENSION_TEXTURE1DARRAY => 14,
                D3D12_UAV_DIMENSION_TEXTURE2D => 15,
                D3D12_UAV_DIMENSION_TEXTURE2DARRAY => 16,
                D3D12_UAV_DIMENSION_TEXTURE3D => 17,
                _ => return None,
            },
        })
    }

    /// A view `super::null_for` makes this null for (to make it once).
    fn example(self) -> super::View {
        use super::View;
        let (mut resource, mut desc) = ([0u32; 14], [0u32; 16]);
        match self {
            Null::View => View::Sampler([0; 13]),
            Null::Buffer => {
                resource[0] = 1;
                View::Placed(false, resource, desc)
            }
            Null::Constant => View::Constant(0, 0),
            Null::Like(d) => {
                desc[1] = d;
                View::Placed(false, resource, desc)
            }
            Null::UnorderedBuffer => {
                resource[0] = 1;
                View::Placed(true, resource, desc)
            }
            Null::Unordered(d) => {
                desc[1] = d as u32;
                View::Placed(true, resource, desc)
            }
        }
    }
}

/// The null `super::null_for` makes for `view`: its choice, step by step.
pub(super) fn null_kind(view: &super::View) -> Null {
    use super::View;
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    let unordered = |buffer: bool, dimension: Option<u32>| {
        if buffer { Null::UnorderedBuffer } else { Null::Unordered(super::null_uav_desc(dimension).ViewDimension.0) }
    };
    let like = |d: u32| if (2..=10).contains(&d) { Null::Like(d) } else { Null::View };
    match view {
        View::Unordered(r, _, desc) => unordered(is_buffer(r) || desc.is_some_and(|d| d[1] == 1), desc.map(|d| d[1])),
        View::Placed(true, resource, desc) => unordered(resource[0] == 1, Some(desc[1])),
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => Null::Buffer,
        View::Placed(false, resource, _) if resource[0] == 1 => Null::Buffer,
        View::Shader(_, Some(desc)) => like(desc[1]),
        View::Placed(false, _, desc) => like(desc[1]),
        View::Constant(..) => Null::Constant,
        _ => Null::View,
    }
}

/// One null descriptor of each kind, in a heap the card does not see, made
/// once and never changed (a source for copies at any time): 18
/// descriptors.
struct Nulls {
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
}

thread_local! {
    /// While [`Nulls`] are made on this thread (and in tests): nulls are made
    /// as before.
    static MAKING: Cell<bool> = const { Cell::new(false) };
}

fn nulls() -> Option<&'static Nulls> {
    static NULLS: std::sync::OnceLock<Option<Nulls>> = std::sync::OnceLock::new();
    if MAKING.get() {
        return None;
    }
    NULLS
        .get_or_init(|| {
            MAKING.set(true);
            let made = make_nulls();
            MAKING.set(false);
            made
        })
        .as_ref()
}

fn make_nulls() -> Option<Nulls> {
    let host = host()?;
    // SAFETY: plain object creation and queries.
    let (heap, start, step) = unsafe {
        let heap: ID3D12DescriptorHeap = host
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: NULL_KINDS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .ok()?;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        (heap, start, host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize)
    };
    let nulls = Nulls { _heap: heap, start, step };
    for kind in all_nulls() {
        let at = kind.at()?;
        super::null_for(&kind.example(), nulls.slot(at));
    }
    Some(nulls)
}

/// Every kind of [`Null`].
fn all_nulls() -> impl Iterator<Item = Null> {
    [Null::View, Null::Buffer, Null::Constant, Null::UnorderedBuffer]
        .into_iter()
        .chain((2..=10).map(Null::Like))
        .chain(
            [
                D3D12_UAV_DIMENSION_TEXTURE1D,
                D3D12_UAV_DIMENSION_TEXTURE1DARRAY,
                D3D12_UAV_DIMENSION_TEXTURE2D,
                D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
                D3D12_UAV_DIMENSION_TEXTURE3D,
            ]
            .map(|d| Null::Unordered(d.0)),
        )
}

impl Nulls {
    fn slot(&self, at: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(at < NULL_KINDS);
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + at as usize * self.step }
    }
}

/// The null of kind `kind` copied into `at` ([`nulls_on`]); false: the
/// caller makes it.
#[inline]
pub(super) fn null_into(kind: Null, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> bool {
    nulls_on() && null_copied(kind, at)
}

fn null_copied(kind: Null, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> bool {
    let (Some(nulls), Some(slot), Some(host)) = (nulls(), kind.at(), host()) else {
        return false;
    };
    // SAFETY: a slot of the nulls into a slot of ours, one descriptor.
    unsafe { host.device.CopyDescriptorsSimple(1, at, nulls.slot(slot), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    tally(NULLS, 1);
    true
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{BATCH, CAP, KEEPING, OPEN, TEST_ON, begin};
    use std::sync::atomic::Ordering::Relaxed;

    /// The 32 bytes of the descriptor at `at`.
    fn bytes(at: D3D12_CPU_DESCRIPTOR_HANDLE) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
        bytes
    }

    /// Slots of a heap written in a burst hold, at its end, what they hold
    /// written one by one; before its end they hold what they held before.
    #[test]
    fn a_batch_writes_what_the_slots_would_hold_alone() {
        let Some(host) = host() else { return };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let first = heap.dynamic(16).unwrap();
        let write = |k: u32| {
            let index = first + k;
            match k % 5 {
                0 => heap.raw_at(index, &buffer, 64 * u64::from(k), 1024),
                1 => heap.null_raw_at(index),
                2 => heap.constant_at(index, &buffer, gpu + 256 * u64::from(k), 256),
                3 => heap.raw_uav_at(index, &buffer, 16 * u64::from(k), 512),
                _ => heap.make_null(index),
            }
        };
        let alone: Vec<[u8; 32]> = (0..16)
            .map(|k| {
                write(k);
                bytes(heap.cpu(first + k))
            })
            .collect();
        for k in 0..16 {
            heap.null_raw_uav_at(first + k);
        }
        let before: Vec<[u8; 32]> = (0..16).map(|k| bytes(heap.cpu(first + k))).collect();
        TEST_ON.set(Some(true));
        {
            let _batch = super::slots(&heap);
            assert!(OPEN.get());
            for k in 0..16 {
                write(k);
            }
            let now: Vec<[u8; 32]> = (0..16).map(|k| bytes(heap.cpu(first + k))).collect();
            assert_eq!(now, before, "nothing written before the burst's end");
        }
        TEST_ON.set(None);
        assert!(!OPEN.get());
        let batched: Vec<[u8; 32]> = (0..16).map(|k| bytes(heap.cpu(first + k))).collect();
        assert_eq!(batched, alone);
        // SAFETY: a plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// Off (as with nothing set), no burst opens and every write is in at
    /// once.
    #[test]
    fn off_no_burst_opens() {
        let Some(heap) = HostHeap::new(false, 4) else { return };
        TEST_ON.set(Some(false));
        let first = heap.dynamic(1).unwrap();
        {
            let _batch = super::slots(&heap);
            assert!(!OPEN.get());
            heap.null_raw_at(first);
            assert!(BATCH.with_borrow(|b| b.to.is_empty()));
        }
        TEST_ON.set(None);
    }

    /// For every kind of view `null_for` tells apart, the cached null of
    /// `null_kind` copied into a slot holds the bytes `null_for` makes in it;
    /// and the switch on, `null_for` gives the same.
    #[test]
    fn cached_nulls_are_the_nulls_made_in_place() {
        use super::{MAKING, NULL_KINDS, TEST_NULLS, all_nulls, null_copied, null_kind};
        let Some(host) = host() else { return };
        // SAFETY: plain heap creation and queries.
        let (_heap, at, other) = unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .unwrap();
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            (heap, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start }, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + step })
        };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 64, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
            },
        };
        let mut views = Vec::new();
        let (mut resource, mut words, mut desc) = ([0u32; 14], [0u32; 10], [0u32; 16]);
        for d in 0..=12u32 {
            words[1] = d;
            desc[1] = d;
            // (No resource objects: none is a buffer by its object.)
            views.push(View::Shader(0, Some(words)));
            views.push(View::Unordered(0, 0, Some(words)));
            resource[0] = 0;
            views.push(View::Placed(false, resource, desc));
            views.push(View::Placed(true, resource, desc));
            resource[0] = 1;
            views.push(View::Placed(false, resource, desc));
            views.push(View::Placed(true, resource, desc));
        }
        views.extend([View::Shader(0, None), View::Unordered(0, 0, None), View::Constant(0x1000, 256), View::Sampler([0; 13])]);
        let mut kinds = std::collections::HashSet::new();
        for view in &views {
            // A view of something first, so that a copy that does nothing shows.
            // SAFETY: a live buffer and a slot of ours.
            unsafe { host.device.CreateShaderResourceView(&buffer, Some(&raw), at) };
            MAKING.set(true);
            null_for(view, at);
            MAKING.set(false);
            let made = bytes(at);
            // SAFETY: as above.
            unsafe { host.device.CreateShaderResourceView(&buffer, Some(&raw), at) };
            let kind = null_kind(view);
            assert!(null_copied(kind, at), "{kind:?} is cached");
            assert_eq!(bytes(at), made, "{view:?} as {kind:?}");
            kinds.insert(format!("{kind:?}"));
            // Switched on, `null_for` copies it.
            TEST_NULLS.set(Some(true));
            // SAFETY: as above.
            unsafe { host.device.CreateShaderResourceView(&buffer, Some(&raw), other) };
            null_for(view, other);
            TEST_NULLS.set(None);
            assert_eq!(bytes(other), made, "{view:?} copied by null_for");
        }
        assert_eq!(kinds.len() as u32, NULL_KINDS, "every kind seen");
        assert_eq!(all_nulls().count() as u32, NULL_KINDS);
    }

    /// Title slots made again in a burst over the heap's slots (as the heaps'
    /// records make them) hold, at its end, what they hold made one by one,
    /// views and raw twins; before it, what they held before, and their
    /// "made" marks are not set; nulls copied, the same again.
    #[test]
    fn title_slots_made_in_a_batch_hold_what_they_hold_made_alone() {
        const SLOTS: u32 = 24;
        let Some(heap) = HostHeap::new(false, 64) else { return };
        if host().is_none() {
            return;
        }
        // Title memory: the records, and a buffer the views are of.
        let records = vec![0u64; 4 * 64];
        let data = vec![0u8; 1 << 17];
        let address = (data.as_ptr() as u64).next_multiple_of(256);
        crate::shadow::register(0x6_0001, address, 1 << 16);
        let handle = |k: u32| records.as_ptr() as u64 + 32 * u64::from(k);
        let write = |base: u64| {
            for k in 0..SLOTS {
                // (Every fifth slot shows no view: a null.)
                if k % 5 == 4 {
                    // SAFETY: a record of ours.
                    unsafe { (handle(k) as *mut [u32; 3]).write_unaligned([0, 0, 0]) };
                    continue;
                }
                let at = base + 256 * u64::from(k);
                crate::descriptor::create_cbv(std::ptr::null(), &[at as u32, (at >> 32) as u32, 256, 0], handle(k));
            }
        };
        let mirror = || {
            for k in 0..SLOTS {
                heap.mirror(k, handle(k), true);
            }
        };
        let shown = || -> Vec<([u8; 32], Option<[u8; 32]>)> {
            (0..SLOTS).map(|k| (bytes(heap.cpu(k)), (k < heap.twins.len() as u32).then(|| bytes(heap.cpu(heap.raw + k))))).collect()
        };
        let marks = || -> Vec<u64> { (0..SLOTS).map(|k| heap.quick[k as usize].load(Relaxed)).collect() };
        write(address);
        mirror();
        let alone = shown();
        let keys = marks();
        // Other views meanwhile.
        write(address + 0x8000);
        mirror();
        let other = shown();
        assert_ne!(other, alone);
        // The first ones again, in a burst.
        write(address);
        TEST_ON.set(Some(true));
        {
            let _batch = super::slots(&heap);
            mirror();
            assert_eq!(shown(), other, "nothing written before the burst's end");
            if quick_mirror() {
                assert!(marks().iter().all(|&m| m == 0), "no mark before the burst's end");
            }
        }
        assert_eq!(shown(), alone);
        assert_eq!(marks(), keys);
        // And again with the nulls copied.
        write(address + 0x8000);
        mirror();
        write(address);
        super::TEST_NULLS.set(Some(true));
        {
            let _batch = super::slots(&heap);
            mirror();
        }
        super::TEST_NULLS.set(None);
        TEST_ON.set(None);
        assert_eq!(shown(), alone, "with the nulls copied");
        crate::shadow::unregister(0x6_0001, address);
    }

    /// The stage hands out slots in turn: none waiting to be copied from is
    /// handed out again, and a full stage ends the burst, more slots than it
    /// has written in the right order.
    #[test]
    fn stage_slots_are_never_handed_out_while_they_wait() {
        let Some(host) = host() else { return };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let (buffer, _) = host.shared_buffer(1 << 20).unwrap();
        let n = 3 * CAP;
        let first = heap.dynamic(n).unwrap();
        let alone: Vec<[u8; 32]> = (0..n)
            .map(|k| {
                heap.raw_at(first + k, &buffer, 16 * u64::from(k), 4096);
                bytes(heap.cpu(first + k))
            })
            .collect();
        for k in 0..n {
            heap.make_null(first + k);
        }
        TEST_ON.set(Some(true));
        {
            let _batch = super::slots(&heap);
            for k in 0..n {
                heap.raw_at(first + k, &buffer, 16 * u64::from(k), 4096);
                BATCH.with_borrow(|b| {
                    let cur = [b.handle(0).unwrap().ptr, b.handle(1).unwrap().ptr];
                    assert_ne!(cur[0], cur[1]);
                    for from in &b.from {
                        assert!(!cur.contains(&from.ptr), "a slot waiting is handed out");
                    }
                    let mut from: Vec<usize> = b.from.iter().map(|f| f.ptr).collect();
                    from.sort_unstable();
                    from.dedup();
                    assert_eq!(from.len(), b.from.len(), "two copies from one slot");
                });
            }
        }
        TEST_ON.set(None);
        let batched: Vec<[u8; 32]> = (0..n).map(|k| bytes(heap.cpu(first + k))).collect();
        assert_eq!(batched, alone);
    }

    /// In a burst, a slot's "made" mark is set at its end; cleared at once.
    #[test]
    fn made_marks_wait_for_the_batchs_end() {
        TEST_ON.set(Some(true));
        let (mark, other) = (std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(5));
        {
            let _batch = begin(0);
            if !OPEN.get() {
                TEST_ON.set(None);
                return; // no host GPU here
            }
            assert!(super::quick(&mark, 7));
            assert_eq!(mark.load(Relaxed), 0);
            assert!(super::quick(&other, 9));
            assert!(!super::quick(&other, 0), "a mark cleared is stored at once");
            other.store(0, Relaxed);
        }
        TEST_ON.set(None);
        assert_eq!(mark.load(Relaxed), 7);
        assert_eq!(other.load(Relaxed), 0, "the waiting mark was dropped");
        assert!(!super::quick(&mark, 3), "no burst: stored by the caller");
    }

    /// In a burst over a heap's slots, a slot lock let go is kept to the
    /// burst's end; a thread that keeps some and finds the next taken ends
    /// its burst first, so two threads never wait for each other.
    #[test]
    fn slot_locks_are_kept_to_the_end_and_never_deadlock() {
        use std::sync::mpsc;
        use std::time::Duration;
        let made = std::sync::Arc::new(Made::new(1 << 16));
        // Two slots of different locks.
        let (a, b) = (1u32, 2u32);
        TEST_ON.set(Some(true));
        let scope = begin(std::ptr::from_ref(&*made) as usize);
        if !OPEN.get() {
            TEST_ON.set(None);
            return; // no host GPU here
        }
        drop(made.lock(a));
        assert!(KEEPING.get(), "kept");
        // Another thread takes b, then wants a (kept here).
        let (took_b, took_b_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        let other = made.clone();
        let thread = std::thread::spawn(move || {
            let held_b = other.lock(b);
            took_b.send(()).unwrap();
            let held_a = other.lock(a);
            drop((held_a, held_b));
            done.send(()).unwrap();
        });
        took_b_rx.recv_timeout(Duration::from_secs(5)).expect("the other thread took b");
        assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err(), "a is kept by the burst");
        // b is taken: the burst ends (a let go) before this waits for b.
        let held_b = made.lock(b);
        done_rx.recv_timeout(Duration::from_secs(5)).expect("no deadlock");
        assert!(!KEEPING.get());
        drop(held_b);
        drop(scope);
        thread.join().unwrap();
        TEST_ON.set(None);
        assert!(!OPEN.get());
    }

    /// A slot lock of another heap than the burst's is let go at once, with
    /// what waits written first.
    #[test]
    fn locks_of_another_heap_are_not_kept() {
        let (mine, theirs) = (Made::new(16), Made::new(16));
        TEST_ON.set(Some(true));
        let scope = begin(std::ptr::from_ref(&mine) as usize);
        if !OPEN.get() {
            TEST_ON.set(None);
            return;
        }
        drop(theirs.lock(3));
        assert!(!KEEPING.get());
        assert!(theirs.locks.iter().all(|l| l.try_lock().is_ok()));
        drop(mine.lock(3));
        assert!(KEEPING.get());
        drop(scope);
        TEST_ON.set(None);
        assert!(!KEEPING.get() && !OPEN.get());
        assert!(mine.locks.iter().all(|l| l.try_lock().is_ok()));
    }

    /// The flush order: a burst is in the visible heap when its scope has
    /// ended (the heaps' records' jobs end before their round is done, and
    /// submissions wait for the round); a write into the visible heap past
    /// the burst lands after it, not under it; a burst begun with the switch
    /// on is written though the switch went off meanwhile (a flip of
    /// `VICTORY_AB`); and what a slot showed is retired only after its new
    /// descriptor is in.
    #[test]
    fn a_burst_is_in_by_its_end_and_never_lands_over_a_later_write() {
        let Some(host) = host() else { return };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let first = heap.dynamic(2).unwrap();
        heap.raw_at(first, &buffer, 0, 256);
        let raw = bytes(heap.cpu(first));
        heap.null_raw_at(first);
        let null = bytes(heap.cpu(first));
        assert_ne!(raw, null);
        // A later write past the burst: the burst's goes in first.
        TEST_ON.set(Some(true));
        {
            let _batch = super::slots(&heap);
            heap.raw_at(first, &buffer, 0, 256);
            assert_eq!(bytes(heap.cpu(first)), null);
            // (As `copy_from` writes: past the burst.)
            super::before_direct();
            assert_eq!(bytes(heap.cpu(first)), raw, "written before the direct write");
            heap.null_raw_at(first);
        }
        assert_eq!(bytes(heap.cpu(first)), null, "the last write wins");
        // The switch goes off inside a burst: it is written all the same.
        {
            let _batch = super::slots(&heap);
            heap.raw_at(first, &buffer, 0, 256);
            TEST_ON.set(Some(false));
            heap.raw_at(first + 1, &buffer, 0, 256);
            assert!(OPEN.get(), "open to its end");
        }
        assert!(!OPEN.get());
        assert_eq!(bytes(heap.cpu(first)), raw);
        assert_eq!(bytes(heap.cpu(first + 1)), raw);
        // What a slot showed waits for the burst's end to be retired.
        TEST_ON.set(Some(true));
        {
            let _batch = super::slots(&heap);
            heap.null_raw_at(first);
            assert_eq!(BATCH.with_borrow(|b| b.retire.len()), 1, "the buffer the slot showed waits");
        }
        assert!(BATCH.with_borrow(|b| b.retire.is_empty()));
        TEST_ON.set(None);
    }

    /// Costs of the calls a slot's descriptor takes on this machine's driver
    /// (printed; `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn descriptor_call_costs() {
        let Some(host) = host() else { return };
        let make = |n: u32, visible: bool| -> ID3D12DescriptorHeap {
            // SAFETY: plain heap creation.
            unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: n,
                        Flags: if visible { D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE } else { D3D12_DESCRIPTOR_HEAP_FLAG_NONE },
                        NodeMask: 0,
                    })
                    .unwrap()
            }
        };
        const N: u32 = 1 << 16;
        const HEAP: u32 = 1 << 21;
        let src = make(64, false);
        let dst = make(HEAP, true);
        // SAFETY: plain queries.
        let (s, d, step) = unsafe {
            (
                src.GetCPUDescriptorHandleForHeapStart().ptr,
                dst.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
            )
        };
        let h = |base: usize, i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i as usize * step };
        let (buffer, _) = host.shared_buffer(1 << 20).unwrap();
        for i in 0..64 {
            null_view(h(s, i));
        }
        // Scattered slots of the big heap, as the title's ring of tables gives.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let slots: Vec<u32> = (0..N)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % u64::from(HEAP)) as u32
            })
            .collect();
        let per = |t: std::time::Instant| t.elapsed().as_nanos() as f64 / f64::from(N);
        let mut to = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 64];
        let mut from = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 64];
        let mut junk = vec![0u8; 64 << 20];
        for round in 0..3 {
            let t = std::time::Instant::now();
            for i in 0..N {
                null_view(h(s, i % 64));
            }
            let create_null = per(t);
            let t = std::time::Instant::now();
            for i in 0..N {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { FirstElement: u64::from(i % 64) * 4, NumElements: 256, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
                    },
                };
                // SAFETY: a live buffer, a slot of ours.
                unsafe { host.device.CreateShaderResourceView(&buffer, Some(&desc), h(s, i % 64)) };
            }
            let create_buffer = per(t);
            // (Caches made cold between the runs.)
            junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            let t = std::time::Instant::now();
            for (i, &slot) in slots.iter().enumerate() {
                // SAFETY: slots of our heaps.
                unsafe { host.device.CopyDescriptorsSimple(1, h(d, slot), h(s, i as u32 % 64), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            }
            let simple = per(t);
            let t = std::time::Instant::now();
            for i in 0..N {
                // SAFETY: as above, into a slot the card does not see.
                unsafe { host.device.CopyDescriptorsSimple(1, h(s, (i + 1) % 64), h(s, i % 64), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            }
            let simple_hidden = per(t);
            // Scattered, with a locked instruction after each (a lock let go):
            // what the heaps' records do without bursts.
            let fence = std::sync::atomic::AtomicU64::new(0);
            junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            let t = std::time::Instant::now();
            for (i, &slot) in slots.iter().enumerate() {
                // SAFETY: slots of our heaps.
                unsafe { host.device.CopyDescriptorsSimple(1, h(d, slot), h(s, i as u32 % 64), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                fence.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let simple_locked = per(t);
            let mut batched = Vec::new();
            for size in [2usize, 8, 32, 64] {
                junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
                let t = std::time::Instant::now();
                for chunk in slots.chunks(size) {
                    for (k, &slot) in chunk.iter().enumerate() {
                        to[k] = h(d, slot);
                        from[k] = h(s, k as u32);
                    }
                    let n = chunk.len() as u32;
                    // SAFETY: slots of our heaps, one each.
                    unsafe { host.device.CopyDescriptors(n, to.as_ptr(), None, n, from.as_ptr(), None, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                    fence.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                batched.push((size, (per(t) * 10.0).round() / 10.0));
            }
            // In order (a table's slots one after another), with and without
            // a locked instruction between (a lock let go, a count).
            let base = (round as u32 + 1) << 18;
            junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            let t = std::time::Instant::now();
            for i in 0..N {
                // SAFETY: slots of our heaps.
                unsafe { host.device.CopyDescriptorsSimple(1, h(d, base + i), h(s, i % 64), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            }
            let in_order = per(t);
            junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            let t = std::time::Instant::now();
            for i in 0..N {
                // SAFETY: slots of our heaps.
                unsafe { host.device.CopyDescriptorsSimple(1, h(d, base + N + i), h(s, i % 64), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                fence.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let in_order_locked = per(t);
            junk.iter_mut().for_each(|b| *b = b.wrapping_add(1));
            let t = std::time::Instant::now();
            for c in 0..N / 32 {
                for k in 0..32 {
                    to[k as usize] = h(d, base + 2 * N + c * 32 + k);
                    from[k as usize] = h(s, k);
                }
                // SAFETY: slots of our heaps, one each.
                unsafe { host.device.CopyDescriptors(32, to.as_ptr(), None, 32, from.as_ptr(), None, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                fence.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let in_order_batched = per(t);
            eprintln!("round {round}: in order: one call each {in_order:.1} ns, with a locked instruction between {in_order_locked:.1}, by 32 {in_order_batched:.1}");
            eprintln!(
                "round {round}: ns per descriptor: create null {create_null:.0}, create buffer view {create_buffer:.0}, CopyDescriptorsSimple into the big heap {simple:.0} (with a locked instruction after each {simple_locked:.0}; into a hidden one {simple_hidden:.0}), CopyDescriptors by (size, ns) {batched:?} (a locked instruction after each call)"
            );
        }
    }
}
