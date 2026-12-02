//! Places the title writes after the submission that reads them was sent
//! (`VICTORY_CARD_STEPS_LEARN=1`; off by default).
//!
//! Without card steps a submission behind flights waits for them, and all its
//! fills read title memory after that; on the console the card reads a
//! constant buffer when the draw runs. Taken ([`super::stage`]), the
//! submission is sent at once: the fills done on the card take their bytes
//! then, and so do the ones left to the CPU, which no flight writes and are
//! done while it is prepared. Some constant buffers are written again by the
//! title's CPU between sending and landing, and the draws then get the bytes
//! of before. Another line of this project saw it with card steps 1 and 2 as
//! skinned characters throwing vertices off, a few times a second.
//!
//! What is done: what each fill of a taken submission read (on the card: read
//! back from the buffer between; on the CPU: the upload memory it filled) is
//! compared with title memory when the submission has landed, before the
//! title is told (what it wrote meanwhile it wrote before the card was to
//! read it). Pages where they differ are learned, and from then on a
//! submission with any fill there is refused: it waits for the flights as
//! without card steps, and its fills read title memory after the wait. The
//! first time is drawn with the old bytes.
//!
//! Only ever towards the old wait: a learned page is never forgotten
//! ([`learn`] only inserts), and what is learned is used in one place only,
//! [`super::Host::take_steps`], to refuse a submission (an `Err`, which
//! [`super::Host::card_steps`] turns into `None`: the submitting thread then
//! waits as it does with card steps off). Nothing here makes a submission
//! taken that would have been refused. A false finding (bytes that differ
//! for another reason) costs a wait, never a picture.
//!
//! With `VICTORY_AB` naming the switch (diagnostics builds) the learning goes
//! on in every phase and only the refusal follows the phase, so a phase that
//! uses the rule finds every place the phases without it saw.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RANGE, ID3D12Resource};

const NAME: &str = "VICTORY_CARD_STEPS_LEARN";
const PAGE: usize = 4096;

/// The pages learned, by number.
static PAGES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

/// Since the last frame-rate line (but [`LEARNED`], counted in all): fills
/// done on the card compared at landing, of them found written again; fills
/// done on the CPU compared, of them found written again; submissions refused
/// for a learned page (the old wait); submissions that would have been, in a
/// phase with the rule off (`VICTORY_AB`); pages learned.
pub(super) static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
pub(super) const CARD_COMPARED: usize = 0;
pub(super) const CARD_LATE: usize = 1;
pub(super) const CPU_COMPARED: usize = 2;
pub(super) const CPU_LATE: usize = 3;
pub(super) const REFUSED: usize = 4;
pub(super) const WOULD_REFUSE: usize = 5;
pub(super) const LEARNED_NOW: usize = 6;

/// Pages learned since the start.
pub(super) static LEARNED: AtomicU64 = AtomicU64::new(0);

/// Whether landed submissions are compared and places learned: the switch is
/// on, or `VICTORY_AB` names it.
pub(super) fn learning() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit(NAME).is_some() {
            return true;
        }
        let on = crate::switch::on(NAME);
        if on {
            tracing::info!("{NAME}=1: card steps learn the places the title writes after sending, and their fills wait from then on");
        }
        on
    })
}

/// Whether what is learned refuses submissions now (with `VICTORY_AB`: in
/// the phases that have it on).
pub(super) fn used() -> bool {
    if !learning() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick(NAME) {
        return on;
    }
    true
}

/// Whether the title was found writing a page of any of `ranges` late. One
/// look at the lock for all (a submission has thousands of fills), none while
/// nothing is learned.
pub(super) fn written_any(ranges: impl Iterator<Item = (usize, usize)>) -> bool {
    if LEARNED.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pages) = pages.as_ref() else {
        return false;
    };
    ranges.into_iter().any(|(from, to)| (from / PAGE..to.div_ceil(PAGE)).any(|page| pages.contains(&page)))
}

/// Whether the title was found writing a page of `[from, to)` late.
#[cfg(test)]
pub(super) fn written(from: usize, to: usize) -> bool {
    written_any(std::iter::once((from, to)))
}

/// The submission has landed: what the fills of `sent` (place, length,
/// place in the buffer between) read, in `back`, compared with title memory
/// now.
pub(super) fn landed(sent: &[(usize, usize, u64)], back: &ID3D12Resource) {
    let Some(end) = sent.iter().map(|&(_, len, at)| at as usize + len).max() else {
        return;
    };
    let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: a read-back buffer the landed list wrote, at least `end` bytes.
    if unsafe { back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: end }), Some(&mut mapped)) }.is_err() || mapped.is_null() {
        return;
    }
    // SAFETY: mapped, `end` bytes.
    compare(sent, unsafe { std::slice::from_raw_parts(mapped as *const u8, end) });
    // SAFETY: mapped above; nothing written.
    unsafe { back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
}

/// [`landed`] with what the card read in `card`.
pub(super) fn compare(sent: &[(usize, usize, u64)], card: &[u8]) {
    let mut now = Vec::new();
    for &(src, len, at) in sent {
        let Some(read) = card.get(at as usize..at as usize + len) else {
            continue;
        };
        now.clear();
        now.resize(len, 0);
        if !crate::host::read_into(src as *const u8, &mut now) {
            continue;
        }
        COUNTS[CARD_COMPARED].fetch_add(1, Ordering::Relaxed);
        if now != read {
            COUNTS[CARD_LATE].fetch_add(1, Ordering::Relaxed);
            learn(src, src + len, "on the card");
        }
    }
}

/// The submission has landed: the fills of it the CPU did when it was
/// prepared (upload memory, place, length) compared with title memory now.
pub(super) fn landed_cpu(cpu: &[(usize, usize, usize)]) {
    let mut now = Vec::new();
    let mut read = Vec::new();
    for &(dst, src, len) in cpu {
        now.clear();
        now.resize(len, 0);
        read.clear();
        read.resize(len, 0);
        // (Both through the guarded read: a fill that was not done leaves
        // nothing to read, and a false finding only costs a wait.)
        if !crate::host::read_into(src as *const u8, &mut now) || !crate::host::read_into(dst as *const u8, &mut read) {
            continue;
        }
        COUNTS[CPU_COMPARED].fetch_add(1, Ordering::Relaxed);
        if now != read {
            COUNTS[CPU_LATE].fetch_add(1, Ordering::Relaxed);
            learn(src, src + len, "on the CPU");
        }
    }
}

/// The pages of `[from, to)` are learned, for good.
fn learn(from: usize, to: usize, by: &str) {
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let pages = pages.get_or_insert_with(Default::default);
    for page in from / PAGE..to.div_ceil(PAGE) {
        if pages.insert(page) {
            let n = LEARNED.fetch_add(1, Ordering::Relaxed) + 1;
            COUNTS[LEARNED_NOW].fetch_add(1, Ordering::Relaxed);
            if n <= 64 || n.is_power_of_two() {
                tracing::info!(
                    page = format_args!("{:#x}", page * PAGE),
                    fill = format_args!("{from:#x}+{:#x}", to - from),
                    by,
                    learned = n,
                    "card steps: the title wrote a constant buffer after the submission that reads it was sent; fills there wait \
                     from now on ({NAME})"
                );
            }
        }
    }
}

/// For the card steps' line: what was compared and learned, per frame.
pub(super) fn text(frames: f64) -> String {
    if !learning() {
        return String::new();
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    format!(
        "; places written after sending ({NAME}, rule {}): {:.1} fills on the card and {:.1} on the CPU compared at landing, \
         {:.2} and {:.2} found written late, {:.2} pages learned ({} in all), {:.2} submissions sent the old way for a \
         learned page, {:.2} would have been with the rule on",
        if used() { "on" } else { "off" },
        c[CARD_COMPARED],
        c[CPU_COMPARED],
        c[CARD_LATE],
        c[CPU_LATE],
        c[LEARNED_NOW],
        LEARNED.load(Ordering::Relaxed),
        c[REFUSED],
        c[WOULD_REFUSE],
    )
}
