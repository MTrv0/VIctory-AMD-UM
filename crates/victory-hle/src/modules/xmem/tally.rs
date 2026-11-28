//! What of the title's memory is where, counted for the log: its physical
//! pages and the sections behind them, the regions it asks committed from
//! `XMemVirtualAlloc`, and `XMemAllocDefault`. Diagnostics only: atomics
//! where the title calls, the rest on a thread of its own every 60 s.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once};
use std::time::Duration;

const MIB: u64 = 1 << 20;

/// Physical pages: bytes the title owns now, freed since the start, and
/// its calls.
pub(super) static PAGES_OWNED: AtomicU64 = AtomicU64::new(0);
pub(super) static PAGES_FREED: AtomicU64 = AtomicU64::new(0);
pub(super) static PAGE_ALLOCS: AtomicU64 = AtomicU64::new(0);
pub(super) static PAGE_FREES: AtomicU64 = AtomicU64::new(0);
/// Sections alive and the bytes committed in them now.
pub(super) static SECTIONS: AtomicU64 = AtomicU64::new(0);
pub(super) static SECTION_COMMITTED: AtomicU64 = AtomicU64::new(0);
/// `XMemVirtualAlloc` with `MEM_COMMIT`: bytes and regions alive, the
/// largest region seen.
static REGION_BYTES: AtomicU64 = AtomicU64::new(0);
static REGION_COUNT: AtomicU64 = AtomicU64::new(0);
static REGION_LARGEST: AtomicU64 = AtomicU64::new(0);
/// `XMemAllocDefault`: calls, bytes asked for, bytes alive (with our
/// alignment room), our alignment room in all, and the host allocator's
/// own (it adds the alignment again above 16).
pub(super) static DEFAULT_CALLS: AtomicU64 = AtomicU64::new(0);
pub(super) static DEFAULT_BYTES: AtomicU64 = AtomicU64::new(0);
pub(super) static DEFAULT_ALIVE: AtomicU64 = AtomicU64::new(0);
pub(super) static DEFAULT_OVER_OURS: AtomicU64 = AtomicU64::new(0);
pub(super) static DEFAULT_OVER_HEAP: AtomicU64 = AtomicU64::new(0);

/// A committed region: its allocation's base, where it starts, its bytes.
#[derive(Clone, Copy)]
struct Region {
    base: usize,
    at: usize,
    len: usize,
}

/// The committed regions alive (a handful; changed only where the title
/// commits or releases one).
static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

fn regions() -> std::sync::MutexGuard<'static, Vec<Region>> {
    REGIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title has `len` bytes committed at `at`, in the allocation at `base`.
pub(super) fn region_committed(base: usize, at: usize, len: usize) {
    start();
    REGION_BYTES.fetch_add(len as u64, Relaxed);
    REGION_COUNT.fetch_add(1, Relaxed);
    REGION_LARGEST.fetch_max(len as u64, Relaxed);
    regions().push(Region { base, at, len });
}

/// The title releases the allocation at `address` (`len` 0) or
/// `[address, address + len)`.
pub(super) fn released(address: usize, len: usize) {
    if REGION_COUNT.load(Relaxed) == 0 {
        return;
    }
    let mut all = regions();
    all.retain(|r| {
        let gone = r.base == address || (len != 0 && (address..address + len).contains(&r.at));
        if gone {
            REGION_BYTES.fetch_sub(r.len as u64, Relaxed);
            REGION_COUNT.fetch_sub(1, Relaxed);
        }
        !gone
    });
}

/// Said at the 1st, 2nd, 4th.. call.
pub(super) fn said(calls: u64) -> bool {
    calls.is_power_of_two()
}

/// The counters, for a memory line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TitleMemory {
    /// Physical pages: bytes owned now, committed in sections now, sections
    /// alive, bytes freed since the start, allocate and free calls.
    pub pages_owned: u64,
    pub pages_committed: u64,
    pub sections: u64,
    pub pages_freed: u64,
    pub page_allocs: u64,
    pub page_frees: u64,
    /// `XMemVirtualAlloc` with `MEM_COMMIT`: bytes and regions alive, the
    /// largest seen.
    pub committed_bytes: u64,
    pub committed_regions: u64,
    pub largest_region: u64,
    /// `XMemAllocDefault`: calls, bytes asked, bytes alive, our alignment
    /// room and the host allocator's (estimated) in all.
    pub default_calls: u64,
    pub default_bytes: u64,
    pub default_alive: u64,
    pub default_over_ours: u64,
    pub default_over_heap: u64,
}

pub fn title_memory() -> TitleMemory {
    TitleMemory {
        pages_owned: PAGES_OWNED.load(Relaxed),
        pages_committed: SECTION_COMMITTED.load(Relaxed),
        sections: SECTIONS.load(Relaxed),
        pages_freed: PAGES_FREED.load(Relaxed),
        page_allocs: PAGE_ALLOCS.load(Relaxed),
        page_frees: PAGE_FREES.load(Relaxed),
        committed_bytes: REGION_BYTES.load(Relaxed),
        committed_regions: REGION_COUNT.load(Relaxed),
        largest_region: REGION_LARGEST.load(Relaxed),
        default_calls: DEFAULT_CALLS.load(Relaxed),
        default_bytes: DEFAULT_BYTES.load(Relaxed),
        default_alive: DEFAULT_ALIVE.load(Relaxed),
        default_over_ours: DEFAULT_OVER_OURS.load(Relaxed),
        default_over_heap: DEFAULT_OVER_HEAP.load(Relaxed),
    }
}

/// The counters in words, one line.
pub fn memory_line() -> String {
    let m = title_memory();
    format!(
        "title memory by kind: physical pages {} MB owned now, {} MB committed in {} sections, {} MB freed \
         since the start ({} allocate calls, {} free calls); committed regions of XMemVirtualAlloc {} MB in {} \
         (largest {} MB); XMemAllocDefault {} calls, {} MB asked, {} MB alive, {} MB of alignment room of ours \
         and about {} MB of the host allocator's{}",
        m.pages_owned / MIB,
        m.pages_committed / MIB,
        m.sections,
        m.pages_freed / MIB,
        m.page_allocs,
        m.page_frees,
        m.committed_bytes / MIB,
        m.committed_regions,
        m.largest_region / MIB,
        m.default_calls,
        m.default_bytes / MIB,
        m.default_alive / MIB,
        m.default_over_ours / MIB,
        m.default_over_heap / MIB,
        super::lazy::line(),
    )
}

/// One 4 KiB page sampled in every this many bytes of the committed regions.
const STRIDE: usize = 256 << 10;
/// Pages asked of the host at a time.
const BATCH: usize = 4096;

/// Of the committed regions alive: bytes in all, and bytes whose sampled
/// page is not in our working set now (never touched, or touched and
/// trimmed by Windows since: the host cannot tell the two apart), and the
/// pages sampled. Regions released meanwhile read as not in it.
pub(super) fn untouched() -> (u64, u64, u64) {
    let all: Vec<Region> = regions().clone();
    sample(&all)
}

/// [`untouched`] of these regions.
fn sample(all: &[Region]) -> (u64, u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    fn ask(batch: &mut Vec<PSAPI_WORKING_SET_EX_INFORMATION>, out: &mut u64) {
        if batch.is_empty() {
            return;
        }
        let size = std::mem::size_of_val(batch.as_slice()) as u32;
        // SAFETY: our own process; the buffer holds `batch.len()` entries.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), batch.as_mut_ptr().cast(), size) } != 0;
        for entry in batch.iter() {
            // SAFETY: plain bits; bit 0 is "valid", in the working set.
            let valid = ok && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            if !valid {
                *out += STRIDE as u64;
            }
        }
        batch.clear();
        // Others' turn at the address space between batches.
        std::thread::yield_now();
    }
    let (mut bytes, mut out, mut sampled) = (0u64, 0u64, 0u64);
    let mut batch: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = Vec::with_capacity(BATCH);
    for &r in all {
        bytes += r.len as u64;
        let mut at = r.at;
        while at < r.at + r.len {
            batch.push(PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: at as *mut _, ..Default::default() });
            sampled += 1;
            if batch.len() == BATCH {
                ask(&mut batch, &mut out);
            }
            at += STRIDE;
        }
    }
    ask(&mut batch, &mut out);
    (bytes, out.min(bytes), sampled)
}

/// Starts the thread that logs the lines every 60 s, once.
pub(super) fn start() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-title-memory".into()).spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(60));
                tracing::info!("{}", memory_line());
                let started = std::time::Instant::now();
                let (bytes, out, sampled) = untouched();
                tracing::info!(
                    "committed regions of XMemVirtualAlloc: {} MB of {} MB not in our working set now (never \
                     touched, or touched and trimmed since: an upper bound of what was never touched), by one 4 KiB \
                     page in each {} KiB ({} pages; about 1 % off), asked in {} ms",
                    out / MIB,
                    bytes / MIB,
                    STRIDE >> 10,
                    sampled,
                    started.elapsed().as_millis(),
                );
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tally_untouched_regions_are_found_by_their_pages() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let len = 64 * STRIDE;
        // SAFETY: a plain allocation of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        region_committed(at, at, len);
        // Half of the sampled pages touched.
        for k in 0..32 {
            // SAFETY: committed above.
            unsafe { ((at + k * STRIDE) as *mut u8).write(1) };
        }
        let mine: Vec<Region> = regions().iter().copied().filter(|r| r.base == at).collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(sample(&mine), (len as u64, 32 * STRIDE as u64, 64));
        released(at, 0);
        assert_eq!(regions().iter().filter(|r| r.base == at).count(), 0);
        // SAFETY: ours.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}
