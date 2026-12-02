//! Title memory the title asked to be read-only to the GPU, left out of what
//! shaders declare they write (`VICTORY_GPU_RO_SKIP=1`; off by default), and
//! a check that shaders never change it (`VICTORY_GPU_RO_CHECK=1`).
//!
//! On the console the GPU's page tables forbid shader stores to pages with a
//! read-only GPU protection (`PAGE_GRAPHICS_READONLY`, `PAGE_GRAPHICS_EXECUTE`,
//! `PAGE_GRAPHICS_EXECUTE_READ`, without `PAGE_GRAPHICS_READWRITE` or
//! `PAGE_GRAPHICS_EXECUTE_READWRITE`; `victory_hle`'s `xmem` tells us). A title
//! may place one big buffer over neighbouring regions of different GPU
//! protections (the world's 174 MB heap: a constant ring the CPU writes,
//! read-only to the GPU, then pools the GPU writes) and bind one raw unordered
//! view over all of it. Every such view then declares the ring written: the
//! fills of constant buffers from the ring wait for the flights or go to card
//! steps, and the ring's pages are snapshot, compared and copied back. With
//! the skip the read-only parts are taken out of the declaration (copies'
//! destinations, [`crate::shadow::Shadow::gpu_writes`] called directly, are
//! unchanged).
//!
//! What it rests on: that no shader of ours writes there either. The check
//! keeps every range declared whole and warns when a compare on the card finds
//! a changed piece over read-only memory; one run with it is the proof the
//! skip needs (only copies compared on the card are looked at).
//!
//! Made writable again (a later allocation, a replaced placeholder or a
//! protection change asking for a writable GPU protection, or memory let go)
//! the memory leaves the read-only set at that call ([`title_memory_gpu_writable`],
//! [`freed`]), so the very next declaration is whole again.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

const SKIP: &str = "VICTORY_GPU_RO_SKIP";

/// The read-only memory, sorted, as disjoint `[start, end)` intervals.
static READONLY: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// The lowest start and highest end in [`READONLY`] (both 0 while it is
/// empty): a look without the lock for the many declarations nowhere near.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last line: bytes of declared shader writes left out, and the
/// declarations clipped.
static LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether declared shader writes leave out read-only memory: the switch is
/// `1`, or `VICTORY_AB` names it and the phase has it; never with the check.
pub(crate) fn skip() -> bool {
    !check() && crate::asked_on!("VICTORY_GPU_RO_SKIP")
}

/// `VICTORY_GPU_RO_CHECK=1` (off by default): ranges stay declared whole, and
/// a compare on the card that finds a changed piece over read-only memory is
/// warned of ([`check_piece`]).
pub(crate) fn check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GPU_RO_CHECK").is_some_and(|v| v == "1"))
}

/// Whether either is asked for (for the log lines).
fn asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit(SKIP).is_some() {
            return true;
        }
        check() || std::env::var_os(SKIP).is_some_and(|v| v == "1")
    })
}

fn set_bounds(all: &[(u64, u64)]) {
    let (lo, hi) = match (all.first(), all.last()) {
        (Some(&(first, _)), Some(&(_, last))) => (first, last),
        _ => (0, 0),
    };
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// Whether `[start, end)` may meet [`READONLY`], by [`BOUNDS`].
fn near(start: u64, end: u64) -> bool {
    start < end && BOUNDS[1].load(Ordering::Relaxed) > start && BOUNDS[0].load(Ordering::Relaxed) < end
}

/// `all` with `[start, end)` added, merged.
fn added(all: &[(u64, u64)], start: u64, end: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(all.len() + 1);
    let (mut s, mut e) = (start, end);
    let mut placed = false;
    for &(a, b) in all {
        if b < s {
            out.push((a, b));
        } else if a > e {
            if !placed {
                out.push((s, e));
                placed = true;
            }
            out.push((a, b));
        } else {
            (s, e) = (s.min(a), e.max(b));
        }
    }
    if !placed {
        out.push((s, e));
    }
    out
}

/// `all` less `[start, end)`.
fn removed(all: &[(u64, u64)], start: u64, end: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(all.len() + 1);
    for &(a, b) in all {
        if b <= start || a >= end {
            out.push((a, b));
            continue;
        }
        if a < start {
            out.push((a, start));
        }
        if b > end {
            out.push((end, b));
        }
    }
    out
}

/// The parts of `[start, end)` not in `all`, in order; `None` if none of it
/// is in `all`.
fn writable_parts(all: &[(u64, u64)], start: u64, end: u64) -> Option<Vec<(u64, u64)>> {
    let first = all.partition_point(|&(_, b)| b <= start);
    if all.get(first).is_none_or(|&(a, _)| a >= end) {
        return None;
    }
    let mut out = Vec::new();
    let mut at = start;
    for &(a, b) in &all[first..] {
        if a >= end {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < end {
        out.push((at, end));
    }
    Some(out)
}

/// The title asked for `[at, at + len)` read-only to the GPU.
pub fn title_memory_gpu_readonly(at: usize, len: usize) {
    let (start, Some(end)) = (at as u64, (at as u64).checked_add(len as u64)) else {
        return;
    };
    if len == 0 {
        return;
    }
    let mut all = READONLY.write().unwrap_or_else(|e| e.into_inner());
    *all = added(&all, start, end);
    set_bounds(&all);
    drop(all);
    if asked() {
        tracing::info!(
            start = format_args!("{start:#x}"),
            len = format_args!("{len:#x}"),
            "GPU-read-only title memory noted ({SKIP}, VICTORY_GPU_RO_CHECK)"
        );
    }
}

/// The title asked for `[at, at + len)` writable by the GPU, or made it anew,
/// or changed its protection to anything but read-only: none of it is
/// read-only from now on. (Called at that call, before the title can hand
/// the card anything that writes there.)
pub fn title_memory_gpu_writable(at: usize, len: usize) {
    let (start, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if !near(start, end) {
        return;
    }
    let mut all = READONLY.write().unwrap_or_else(|e| e.into_inner());
    *all = removed(&all, start, end);
    set_bounds(&all);
}

/// The title let go of `[at, at + len)` (`len` 0: the allocation at `at`,
/// whose end is `end`, asked of the host before it is freed): its read-only
/// parts are forgotten.
pub(crate) fn freed(at: usize, len: usize, end: impl FnOnce() -> usize) {
    if BOUNDS[1].load(Ordering::Relaxed) <= at as u64 {
        return;
    }
    let len = if len != 0 { len } else { end().saturating_sub(at) };
    if len != 0 {
        title_memory_gpu_writable(at, len);
        return;
    }
    // (The host could not say: the whole interval that holds `at` goes.)
    let at = at as u64;
    let mut all = READONLY.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|&(a, b)| !(a <= at && at < b));
    set_bounds(&all);
}

/// Whether `[start, start + len)` meets read-only memory.
pub(crate) fn overlaps(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    if !near(start, end) {
        return false;
    }
    let all = READONLY.read().unwrap_or_else(|e| e.into_inner());
    writable_parts(&all, start, end).is_some()
}

/// Shaders of `list` may write `[address, address + len)` of `shadow`
/// through an unordered view: declared ([`crate::shadow::Shadow::gpu_writes`]),
/// less the read-only parts while [`skip`] is on.
pub(crate) fn shader_writes(shadow: &std::sync::Arc<crate::shadow::Shadow>, list: &crate::host::HostList, address: u64, len: u64) {
    let end = address.saturating_add(len.min(shadow.left(address)));
    if near(address, end) && skip() {
        let parts = {
            let all = READONLY.read().unwrap_or_else(|e| e.into_inner());
            writable_parts(&all, address, end)
        };
        if let Some(parts) = parts {
            let kept: u64 = parts.iter().map(|&(a, b)| b - a).sum();
            LEFT[0].fetch_add(end - address - kept, Ordering::Relaxed);
            LEFT[1].fetch_add(1, Ordering::Relaxed);
            for (a, b) in parts {
                shadow.gpu_writes(list, a, b - a);
            }
            return;
        }
    }
    shadow.gpu_writes(list, address, len);
}

/// [`check`]: a piece `[at, at + len)` of a copy that a compare on the card
/// found changed after the submission's shaders (`declared`: the range it was
/// declared in), warned of if it meets read-only memory. True if it did.
pub(crate) fn check_piece(at: u64, len: u64, declared: (usize, usize)) -> bool {
    if !overlaps(at, len) {
        return false;
    }
    static WARNED: AtomicU64 = AtomicU64::new(0);
    let n = WARNED.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::warn!(
            hit = n,
            piece = format_args!("{at:#x}..{:#x}", at + len),
            declared = format_args!("{:#x}..{:#x}", declared.0, declared.1),
            "VICTORY_GPU_RO_CHECK: a compare on the card saw changed bytes in GPU-read-only memory"
        );
    }
    true
}

/// For a frame-rate line: what was left out, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    if !asked() {
        return;
    }
    let [bytes, n] = LEFT.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let intervals = READONLY.read().unwrap_or_else(|e| e.into_inner()).len();
    tracing::info!(
        "GPU-read-only title memory ({SKIP} {}, VICTORY_GPU_RO_CHECK {}): {intervals} ranges known; per frame {n:.1} declared \
         shader writes clipped, {:.1} MB left out",
        if skip() { "on" } else { "off" },
        if check() { "on" } else { "off" },
        bytes / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_merge_split_and_clip() {
        let all = added(&[], 100, 200);
        let all = added(&all, 300, 400);
        assert_eq!(all, [(100, 200), (300, 400)]);
        // Touching and overlapping ones merge.
        assert_eq!(added(&all, 200, 300), [(100, 400)]);
        assert_eq!(added(&all, 150, 350), [(100, 400)]);
        assert_eq!(added(&all, 10, 20), [(10, 20), (100, 200), (300, 400)]);
        // Made writable: split around it.
        assert_eq!(removed(&all, 150, 160), [(100, 150), (160, 200), (300, 400)]);
        assert_eq!(removed(&all, 0, 1000), []);
        assert_eq!(removed(&all, 200, 300), all);
        // What a declaration keeps.
        assert_eq!(writable_parts(&all, 0, 100), None);
        assert_eq!(writable_parts(&all, 200, 300), None);
        assert_eq!(writable_parts(&all, 50, 450), Some(vec![(50, 100), (200, 300), (400, 450)]));
        assert_eq!(writable_parts(&all, 120, 180), Some(vec![]));
        assert_eq!(writable_parts(&all, 150, 350), Some(vec![(200, 300)]));
    }

    /// Read-only, then writable again: from that call on nothing of it is
    /// left out; and memory let go is forgotten.
    #[test]
    fn writable_again_ends_the_skip_at_once() {
        // Addresses no other test notes (the set is the process's).
        let base = 0x7ff0_0000_0000usize;
        title_memory_gpu_readonly(base, 0x10000);
        assert!(overlaps(base as u64 + 0x100, 16));
        title_memory_gpu_writable(base + 0x8000, 0x1000);
        assert!(!overlaps(base as u64 + 0x8000, 0x1000));
        assert!(overlaps(base as u64 + 0x7000, 0x1000) && overlaps(base as u64 + 0x9000, 0x1000));
        freed(base, 0, || base + 0x10000);
        assert!(!overlaps(base as u64, 0x10000));
        title_memory_gpu_readonly(base, 0x1000);
        freed(base, 0, || base);
        assert!(!overlaps(base as u64, 0x1000));
    }
}
