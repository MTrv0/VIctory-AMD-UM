//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! What the title does (game_scarlett_master.exe, the routine at image
//! +0x1e86440, reached at its start): one `XMemVirtualAlloc` of the five
//! sizes it is given together (kind 0x42000: a reservation of 64 KiB
//! pages, flags 7: graphics memory below 4 GiB, 185 MB at 0x34310000 in
//! every run so far), split into five placeholders (`VirtualFree` with
//! `MEM_PRESERVE_PLACEHOLDER`), each turned into graphics memory of its own
//! protection (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and five
//! `XMemMapPhysicalPages`, in order, each from the next page of that one
//! array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. The title's 174 MB buffer at
//! 0x34e10000 (where its ring of constants lies, and what the skinning
//! passes write through one view of all of it) is in it; it is never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;

/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
///
/// Under Wine `1` leaves it off and `force` turns it on: with vkd3d-proton
/// (Proton-CachyOS, an RX 7800 XT on RADV, 2026-11-28) the heap opened over
/// the title's memory and the title then never left its first black screen
/// (13 draws a frame for three minutes, no sound after the first command);
/// with the port off the same PC played. What the card reads and writes in
/// place there is not known to be the title's own pages.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| {
        let value = std::env::var("VICTORY_PORT_CONSTANTS").ok();
        let wine = on_wine();
        let on = switched_on(value.as_deref(), wine);
        if wine && !on && value.as_deref().map(str::trim) == Some("1") {
            tracing::warn!(
                "renderer port 1 is left off under Wine (VICTORY_PORT_CONSTANTS=1): with vkd3d-proton the title did not start with it; \
                 VICTORY_PORT_CONSTANTS=force turns it on all the same"
            );
        }
        on
    })
}

/// Whether the switch's value turns the port on: `1` not under Wine, `force` anywhere.
/// (The same rule is in `victory_hle`'s `xmem`, for its half.)
fn switched_on(value: Option<&str>, wine: bool) -> bool {
    match value.map(str::trim) {
        Some("force") => true,
        Some("1") => !wine,
        _ => false,
    }
}

/// Whether we run under Wine (its ntdll exports `wine_get_version`).
fn on_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    // SAFETY: plain lookups in ntdll, always loaded.
    unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
    }
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: regions opened, their bytes; title buffers and windows
/// placed; refused because the memory is not one stretch of a section,
/// not committed, refused by the host; regions forgotten because the title
/// mapped other pages there. Then, since the last line: fills read out of
/// ported memory on the CPU, their bytes, buffer copies on the CPU that
/// touch it, their bytes.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// Whether `[at, at + len)` may be ported: in the title's 32-bit graphics
/// memory.
pub(crate) fn wanted(at: u64, len: u64) -> bool {
    on() && at.checked_add(len).is_some_and(|end| end <= LOW && len > 0)
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len) {
        return None;
    }
    let host = crate::host::host()?;
    match place_in(&host.device, start, len) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            let n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// [`place_for`]'s work: the region holding the pages of `[start, start +
/// len)`, opened if none does, and a buffer placed in it. `Err` with the
/// statistic to count and why.
pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let region = open_region(device, at, end)?;
            regions.push(region);
            let n = regions.len() - 1;
            let r = &regions[n];
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            bounds(&regions);
            n
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, at - region.start, end - at).map_err(|e| (6, format!("no buffer placed in the region: {e}")))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap: region.heap.clone(), gpu, bias: start - at })
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64) -> Result<Region, (usize, String)> {
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        return Err((3, format!("not one stretch of a section: {:?}", cover(at as usize, (end - at) as usize))));
    };
    // The whole stretch, kept to what may be ported: the next buffer in it
    // finds the region made.
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST {
        // Only what was asked for.
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err((5, format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{section:#x}"),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{view:#x}"),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            // shortcut: the view stays mapped for good (the heap holds its
            // pages while anything names it).
            Ok(Region { start: first, end: first + bytes, heap })
        }
        Err(e) => {
            unmap();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// `VICTORY_PORT_CENSUS=1`: a count, changing nothing, of the title buffers
/// and windows that get a host copy and lie outside what the port takes
/// (at or over 4 GiB): how many, and how many bytes, are one stretch of a
/// section and so could be used in place if the port took all of the
/// title's memory (another fork's `PORT_ALL`), and how many are not, by
/// why. Unset: nothing is counted.
fn census_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| census_asked(std::env::var("VICTORY_PORT_CENSUS").ok().as_deref()))
}

fn census_asked(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// The census's sizes: under 64 KiB, under 1 MiB, under 16 MiB, the rest.
const CENSUS_SIZES: [u64; 3] = [64 << 10, 1 << 20, 16 << 20];

/// Counts and bytes since the start, by kind (buffer, window), by verdict
/// (one stretch that a region could hold; a run of one section the region
/// rules refuse; views from more than one place; holes; no view) and by
/// size ([`CENSUS_SIZES`]).
static CENSUS: [AtomicU64; 2 * 5 * 4 * 2] = [const { AtomicU64::new(0) }; 2 * 5 * 4 * 2];

/// The stretches the census found, by their first address: what regions
/// would be opened, and how many bytes they would hold in the PC's memory.
static CENSUS_STRETCHES: Mutex<std::collections::BTreeMap<u64, u64>> = Mutex::new(std::collections::BTreeMap::new());

/// The census's verdict on `[start, start + len)` with what `cover` and
/// `stretch` say of its 64 KiB-aligned range: 0 a region could hold it
/// (with the region's first address and bytes), 1 one run of a section
/// that [`open_region`]'s rules refuse, 2 scattered, 3 holes, 4 no view.
fn census_verdict(at: u64, end: u64, cover: &crate::inplace::Cover, stretch: Option<(usize, usize, usize, u64)>) -> (usize, Option<(u64, u64)>) {
    use crate::inplace::Cover;
    match cover {
        Cover::None => (4, None),
        Cover::Holes => (3, None),
        Cover::Scattered => (2, None),
        Cover::Run(..) => {
            let Some((first, bytes, _, offset)) = stretch else {
                return (1, None);
            };
            // As `open_region`, without its line at 4 GiB.
            let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
            if bytes > MOST {
                offset += at.saturating_sub(first);
                (first, bytes) = (at, end - at);
            }
            if bytes > MOST || first > at || first + bytes < end || offset % K64 != 0 {
                (1, None)
            } else {
                (0, Some((first, bytes)))
            }
        }
    }
}

/// A title buffer or window of `[start, start + len)` is about to get a
/// host copy: counted with [`census_on`]. Memory the port takes already
/// is not counted (it was tried and refused, which [`log`] says).
pub(crate) fn census(start: u64, len: u64, window: bool) {
    if !census_on() || len == 0 || wanted(start, len) {
        return;
    }
    let Some(stop) = start.checked_add(len) else {
        return;
    };
    let at = start & !(K64 - 1);
    let end = stop.next_multiple_of(K64);
    let cover = cover(at as usize, (end - at) as usize);
    let stretch = matches!(cover, crate::inplace::Cover::Run(..)).then(|| stretch(at as usize, (end - at) as usize)).flatten();
    let (verdict, region) = census_verdict(at, end, &cover, stretch);
    let size = CENSUS_SIZES.iter().position(|&most| len < most).unwrap_or(CENSUS_SIZES.len());
    let i = ((usize::from(window) * 5 + verdict) * 4 + size) * 2;
    CENSUS[i].fetch_add(1, Ordering::Relaxed);
    CENSUS[i + 1].fetch_add(len, Ordering::Relaxed);
    if let Some((first, bytes)) = region {
        let mut stretches = CENSUS_STRETCHES.lock().unwrap_or_else(|e| e.into_inner());
        let held = stretches.entry(first).or_insert(0);
        *held = (*held).max(bytes);
    }
}

/// The census's line: every count since the start.
fn census_line() {
    if !census_on() {
        return;
    }
    let c: Vec<u64> = CENSUS.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    let cell = |window: usize, verdict: usize| -> String {
        let at = (window * 5 + verdict) * 4 * 2;
        let (n, bytes) = (0..4).fold((0, 0), |(n, b), size| (n + c[at + size * 2], b + c[at + size * 2 + 1]));
        let sizes: Vec<String> = (0..4).map(|size| format!("{}/{}", c[at + size * 2], c[at + size * 2 + 1] >> 20)).collect();
        format!("{n} ({} MB; by size {})", bytes >> 20, sizes.join(" "))
    };
    let (regions, held) = {
        let stretches = CENSUS_STRETCHES.lock().unwrap_or_else(|e| e.into_inner());
        (stretches.len(), stretches.values().sum::<u64>())
    };
    tracing::info!(
        "renderer port 1, a census (VICTORY_PORT_CENSUS=1; nothing is changed by it): host copies made since the start of title memory at or over 4 GiB, \
         each as count (MB; by size under 64 KiB, under 1 MiB, under 16 MiB, larger as count/MB). BUFFERS: one stretch of a section, could be in place {}; \
         one section but not a region {}; from more than one place {}; with holes {}; no view {}. WINDOWS: could be in place {}; not a region {}; \
         from more than one place {}; with holes {}; no view {}. The stretches they lie in: {regions} regions, {} MB that would be held in the PC's memory",
        cell(0, 0),
        cell(0, 1),
        cell(0, 2),
        cell(0, 3),
        cell(0, 4),
        cell(1, 0),
        cell(1, 1),
        cell(1, 2),
        cell(1, 3),
        cell(1, 4),
        held >> 20,
    );
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    census_line();
    if !on() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there)",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
    );
}

#[cfg(test)]
mod census_tests {
    use super::*;
    use crate::inplace::Cover;

    /// Only `1` turns the census on (what the run `jaxeset` sets).
    #[test]
    fn the_census_is_asked_for_with_1_only() {
        assert!(census_asked(Some("1")) && census_asked(Some(" 1 ")));
        assert!(!census_asked(None) && !census_asked(Some("0")) && !census_asked(Some("")) && !census_asked(Some("on")));
    }

    /// A run of one section whose stretch holds the range is a region; a
    /// stretch over the most of a region is cut to the range itself; an
    /// offset off the 64 KiB grid, or anything but a run, is not one.
    #[test]
    fn the_verdict_follows_the_rules_a_region_is_opened_by() {
        let (at, end) = (0x1_4000_0000u64, 0x1_4004_0000u64);
        let run = Cover::Run(7, 0x20000);
        let whole = Some((0x1_3000_0000usize, 0x2000_0000usize, 7usize, 0x1_0000u64));
        assert_eq!(census_verdict(at, end, &run, whole), (0, Some((0x1_3000_0000, 0x2000_0000))));
        // Larger than a region may be: the range alone.
        let long = Some((0x1_0000_0000usize, 0x8000_0000usize, 7usize, 0u64));
        assert_eq!(census_verdict(at, end, &run, long), (0, Some((at, end - at))));
        // The stretch's offset is not on the grid.
        let off = Some((0x1_3000_0000usize, 0x2000_0000usize, 7usize, 0x1000u64));
        assert_eq!(census_verdict(at, end, &run, off).0, 1);
        // The stretch does not hold the range's end.
        let short = Some((0x1_3000_0000usize, 0x1000_0000usize, 7usize, 0u64));
        assert_eq!(census_verdict(at, end, &run, short).0, 1);
        assert_eq!(census_verdict(at, end, &run, None).0, 1);
        assert_eq!(census_verdict(at, end, &Cover::Scattered, None), (2, None));
        assert_eq!(census_verdict(at, end, &Cover::Holes, None), (3, None));
        assert_eq!(census_verdict(at, end, &Cover::None, None), (4, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under Wine the usual value leaves the port off; `force` is for trying it there.
    #[test]
    fn the_switch_is_off_under_wine_unless_forced() {
        assert!(switched_on(Some("1"), false) && switched_on(Some(" 1 "), false));
        assert!(!switched_on(Some("1"), true), "on under Wine, where the title did not start with it");
        assert!(switched_on(Some("force"), true) && switched_on(Some("force"), false));
        assert!(!switched_on(None, false) && !switched_on(Some("0"), false) && !switched_on(Some("0"), true) && !switched_on(Some(""), false));
    }

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0xe_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
}
