//! Title writes the write tracking finds under a texture picked by index,
//! told to the texture pass (`VICTORY_TITLE_WRITES_TELL=1`; off unless set,
//! A/B-able by that name with `VICTORY_AB` in diagnostics builds).
//!
//! A texture picked by index is uploaded by itself, and its upload asks
//! neither the kernel's write watch nor the guards; afterwards its slot is
//! looked at again a few times (`crate::draw` `RECHECK_FRAMES`: 4, 12, 40,
//! 120, 400 frames on), a fingerprint of its memory against the upload's.
//! What the write tracking finds written there for the buffers and other
//! copies of the same memory was known and not passed on, so the slot showed
//! the bytes from before until a look happened on the change: the warning
//! "a texture picked by index changed after its upload with nothing to tell
//! of it" with `frames_after_upload=74` (run diag1). Here such a find brings
//! that slot's next look forward.
//!
//! It only ever makes a look come sooner. [`TextureQueue::told`] moves a
//! waiting look to an earlier frame and never to a later one, and changes
//! nothing else of the slot; a look brought forward that finds the memory as
//! uploaded (the write it was told of came before the upload read it, or
//! lies outside what the fingerprint reads) puts the look the slot waited
//! for back at its frame, with its count of looks as it was
//! ([`TextureQueue::untold`]): the looks without the switch all still come,
//! each at its frame or sooner. No slot leaves the queue for it. With the
//! switch off nothing is kept and nothing told.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{HostHeap, SPANNED, TextureQueue, join};

/// The switch.
pub(crate) fn on() -> bool {
    crate::asked_on!("VICTORY_TITLE_WRITES_TELL")
}

/// Whether the textures' blocks are kept (`crate::watch::texture_blocks`):
/// the switch is set, or `VICTORY_AB` may turn it on in a later phase (the
/// blocks of textures uploaded before are known then).
fn kept() -> bool {
    static KEPT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KEPT.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_TITLE_WRITES_TELL").is_some() {
            return true;
        }
        std::env::var_os("VICTORY_TITLE_WRITES_TELL").is_some_and(|v| v == "1")
    })
}

/// Title memory the title wrote, as the write tracking found it since a
/// texture pass last took the ranges: by the kernel's write watch (`[0]`),
/// by a fault on a guarded block (`[1]`).
static TITLE_WROTE: Mutex<[Vec<(u64, u64)>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

/// Since the start: ranges the kernel's write watch found written under
/// texture views; guarded blocks faulted open there; ranges dropped because
/// no pass took them; looks brought forward; of those, looks that found the
/// change, and looks that found the memory as uploaded (put back).
pub(crate) static TOLD: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const ASKED: usize = 0;
const FAULTED: usize = 1;
const DROPPED: usize = 2;
const BROUGHT: usize = 3;
const FOUND: usize = 4;
const PUT_BACK: usize = 5;

/// A slot of a texture picked by index was uploaded whole from `at`
/// (address, bytes), and is looked at again: its blocks are noted.
pub(super) fn uploaded(at: (u64, u64)) {
    if kept() {
        crate::watch::texture_blocks(at.0 as usize, at.1 as usize);
    }
}

/// The write tracking found title memory `[at, at + len)` written by the
/// title: `faulted`, by a fault on a guarded block (the write has begun and
/// goes on behind it). Called from the fault handler and with the guards'
/// locks held: locks one mutex of its own and calls nothing else.
pub(crate) fn title_wrote(at: usize, len: usize, faulted: bool) {
    if !on() {
        return;
    }
    title_wrote_ranges(std::iter::once((at as u64, at.saturating_add(len) as u64)), faulted);
}

/// [`title_wrote`] for what a kernel asking found: 64 KiB pages by number,
/// each with its written 4 KiB parts (a bit each). The parts are kept as they
/// are: a texture's last level that shares a page with another resource is
/// not told of the other's writes.
pub(crate) fn title_wrote_pages(pages: &[(usize, u16)]) {
    const PAGE: u64 = crate::watch::PAGE as u64;
    const PART: u64 = PAGE / 16;
    if !on()
        || !pages.iter().any(|&(page, _)| crate::watch::texture_blocks_any(page * crate::watch::PAGE, (page + 1) * crate::watch::PAGE))
    {
        return;
    }
    title_wrote_ranges(runs(pages, PAGE, PART).into_iter(), false);
}

/// The runs of written parts of `pages` (page number, a bit per part of
/// `part` bytes), as byte ranges; runs that touch made one.
fn runs(pages: &[(usize, u16)], page: u64, part: u64) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for &(at, parts) in pages {
        let base = at as u64 * page;
        let mut bits = u32::from(parts);
        while bits != 0 {
            let low = bits.trailing_zeros();
            let high = low + (bits >> low).trailing_ones();
            let (start, end) = (base + u64::from(low) * part, base + u64::from(high) * part);
            match runs.last_mut() {
                Some(last) if last.1 == start => last.1 = end,
                _ => runs.push((start, end)),
            }
            bits &= !((1u32 << high) - 1);
        }
    }
    runs
}

fn title_wrote_ranges(ranges: impl Iterator<Item = (u64, u64)>, faulted: bool) {
    /// Ranges kept until a pass takes them.
    const MOST: usize = 1 << 14;
    let (low, high) = (SPANNED[0].load(Relaxed), SPANNED[1].load(Relaxed));
    // (Only where a texture uploaded whole may wait for a look: most of what
    // the kernel finds written is buffers'.)
    let mut ranges = ranges
        .filter(|&(start, end)| end > low && start < high && crate::watch::texture_blocks_any(start as usize, end as usize))
        .peekable();
    if ranges.peek().is_none() {
        return;
    }
    let mut kept = TITLE_WROTE.lock().unwrap_or_else(|e| e.into_inner());
    let kept = &mut kept[usize::from(faulted)];
    for (start, end) in ranges {
        TOLD[if faulted { FAULTED } else { ASKED }].fetch_add(1, Relaxed);
        if let Some(last) = kept.last_mut()
            && last.1 == start
        {
            last.1 = end;
            continue;
        }
        if kept.len() >= MOST {
            // No pass runs: the slots there are looked at when they are
            // due, as without the switch.
            TOLD[DROPPED].fetch_add(kept.len() as u64, Relaxed);
            kept.clear();
        }
        kept.push((start, end));
    }
}

/// Whether ranges wait for a pass ([`HostHeap::texture_news`]).
pub(super) fn waiting() -> bool {
    on() && TITLE_WROTE.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|r| !r.is_empty())
}

impl TextureQueue {
    /// The write tracking found the memory of slot `index` written: if the
    /// slot waits for a look at it (uploaded whole, [`TextureQueue::recheck`])
    /// and that look is due after frame `due`, it is due from `due` now, and
    /// the frame it was due at is kept ([`TextureQueue::untold`]). A slot
    /// held back for want of room on the card is left as it is (a look would
    /// find no room and hold it again). Whether the look was brought forward.
    /// Never later: a look due at `due` or sooner is left alone.
    pub(super) fn told(&mut self, index: u32, due: u64) -> bool {
        if self.held.contains_key(&index) {
            return false;
        }
        let Some(w) = self.slots.get_mut(&index).filter(|w| w.checked.2 != 0) else {
            return false;
        };
        if due >= w.due {
            return false;
        }
        if w.told == 0 {
            w.told = w.due;
        }
        w.due = due;
        true
    }

    /// A look brought forward ([`TextureQueue::told`]) found slot `index`'s
    /// memory as it was uploaded: the look the slot waited for is due at its
    /// frame again, as if nothing had been told. Whether it was put back
    /// (the slot was brought forward, is still the write the pass was
    /// handed, and its look was not due by `frame` anyway: then this look
    /// counts as the one it waited for).
    pub(super) fn untold(&mut self, index: u32, write: u64, frame: u64) -> bool {
        let Some(w) = self.same(index, write) else {
            return false;
        };
        let told = std::mem::take(&mut w.told);
        if told <= frame {
            return false;
        }
        w.due = told;
        true
    }

    /// Whether slot `index`'s look was brought forward by the write
    /// tracking (and not looked at since).
    fn was_told(&self, index: u32) -> bool {
        self.slots.get(&index).is_some_and(|w| w.told != 0)
    }
}

impl HostHeap {
    /// Takes the ranges the title wrote as the write tracking found them
    /// since the last call ([`title_wrote`]) and brings the next look of the
    /// slots of the textures there that were uploaded whole and wait for it
    /// forward ([`TextureQueue::told`]): for those found by the kernel's
    /// write watch to now (the bytes were there before the asking), for
    /// those whose guarded block a write faulted open to the next frame (by
    /// when that write is done). The look compares the memory's fingerprint
    /// with the upload's (a read of 48 KiB at most); a change is uploaded at
    /// once. Only slots in the queue: one out of it is left as before. Slots
    /// tables read are left to their draws. Returns how many slots it brought
    /// forward.
    pub(crate) fn texture_slots_title_wrote(&self, frame: u64) -> usize {
        if self.sampler || !on() {
            return 0;
        }
        let [mut asked, mut faulted] = {
            let mut kept = TITLE_WROTE.lock().unwrap_or_else(|e| e.into_inner());
            if kept.iter().all(Vec::is_empty) {
                return 0;
            }
            std::mem::take(&mut *kept)
        };
        let mut made = 0;
        for (ranges, after) in [(&mut asked, 0), (&mut faulted, 1)] {
            if ranges.is_empty() {
                continue;
            }
            join(ranges);
            let mut slots: Vec<u32> = {
                let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
                ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
            };
            if slots.is_empty() {
                continue;
            }
            slots.sort_unstable();
            slots.dedup();
            slots.retain(|&slot| !self.tabled_lately(slot, frame));
            let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
            made += slots.iter().filter(|&&slot| textures.told(slot, frame + after)).count();
        }
        TOLD[BROUGHT].fetch_add(made as u64, Relaxed);
        made
    }

    /// The pass's look at slot `index` (handed out with `write`) found its
    /// memory as uploaded: see [`TextureQueue::untold`]. Whether the look the
    /// slot waited for was put back at its frame (the pass is then done with
    /// the slot).
    pub(crate) fn texture_slot_untold(&self, index: u32, write: u64, frame: u64) -> bool {
        if !on() {
            return false;
        }
        let back = self.textures.lock().unwrap_or_else(|e| e.into_inner()).untold(index, write, frame);
        if back {
            TOLD[PUT_BACK].fetch_add(1, Relaxed);
        }
        back
    }

    /// The pass's look at slot `index` found its memory changed: whether the
    /// write tracking had told of it (the look was brought forward), so it
    /// is no change "with nothing to tell of it". Counted.
    pub(crate) fn texture_slot_told_found(&self, index: u32) -> bool {
        if !on() {
            return false;
        }
        let told = self.textures.lock().unwrap_or_else(|e| e.into_inner()).was_told(index);
        if told {
            TOLD[FOUND].fetch_add(1, Relaxed);
        }
        told
    }
}

/// For the line of writes behind the guards (`crate::host`): what was told
/// per frame since that line last said it (diagnostics builds; frames as
/// presented), or nothing with the switch off.
pub(crate) fn text() -> String {
    if !on() {
        return String::new();
    }
    #[cfg(feature = "diagnostics")]
    {
        static LAST: Mutex<(u64, [u64; 6])> = Mutex::new((0, [0; 6]));
        let now = TOLD.each_ref().map(|c| c.load(Relaxed));
        let presented = crate::queue::presented();
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let frames = presented.saturating_sub(last.0).max(1) as f64;
        let per = |i: usize| now[i].saturating_sub(last.1[i]) as f64 / frames;
        let text = format!(
            "; title writes told to textures picked by index per frame (VICTORY_TITLE_WRITES_TELL): {:.1} ranges by kernel \
             askings, {:.1} guarded blocks faulted open, {:.2} looks brought forward, of which {:.2} found the change and {:.2} \
             the memory as uploaded (put back at their frame); {} ranges dropped since the start",
            per(ASKED),
            per(FAULTED),
            per(BROUGHT),
            per(FOUND),
            per(PUT_BACK),
            now[DROPPED],
        );
        *last = (presented, now);
        text
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let n = TOLD.each_ref().map(|c| c.load(Relaxed));
        format!(
            "; title writes told to textures picked by index since the start (VICTORY_TITLE_WRITES_TELL): {} ranges by kernel \
             askings, {} guarded blocks faulted open, {} looks brought forward, of which {} found the change and {} the memory as \
             uploaded; {} ranges dropped",
            n[ASKED], n[FAULTED], n[BROUGHT], n[FOUND], n[PUT_BACK], n[DROPPED],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slot written, handed out once and uploaded whole: waits for its
    /// look at `due`. The write it was handed out with.
    fn uploaded_whole(q: &mut TextureQueue, index: u32, due: u64) -> u64 {
        q.written(index, 1, 0, false);
        let write = q.due(1, 100).iter().find(|d| d.0 == index).expect("due").1;
        q.recheck(index, write, due, (0x1000, 0x2000), 5, 0, 1, false);
        write
    }

    /// A look is only ever brought forward: a told frame later than the one
    /// due, or the same, changes nothing; one sooner moves it there.
    #[test]
    fn a_told_look_comes_sooner_and_never_later() {
        let mut q = TextureQueue::default();
        uploaded_whole(&mut q, 7, 10);
        assert!(!q.told(7, 10), "the frame it is due at");
        assert!(!q.told(7, 12), "later");
        assert!(q.due(9, 100).is_empty());
        assert!(q.told(7, 3));
        assert_eq!(q.due(3, 100).len(), 1, "due from frame 3");
        assert!(q.due(2, 100).is_empty());
        // Told again, later than now but sooner than it was: stays at 3.
        assert!(!q.told(7, 5));
        assert!(q.told(7, 2));
        assert_eq!(q.slots[&7].told, 10, "the frame it waited for is kept from the first telling");
        // A slot not waiting for a look (never uploaded), or not in the
        // queue, is not told.
        q.written(8, 1, 20, false);
        assert!(!q.told(8, 2));
        assert!(!q.told(9, 2));
        assert_eq!(q.slots[&8].due, 20);
    }

    /// A look brought forward that finds the memory as uploaded puts the
    /// look the slot waited for back at its frame, its count of looks as it
    /// was; one that comes when the look was due anyway counts as that look.
    #[test]
    fn a_look_that_finds_nothing_goes_back_to_its_frame() {
        let mut q = TextureQueue::default();
        let write = uploaded_whole(&mut q, 7, 10);
        let looks = q.checked(7).expect("waits").3;
        assert!(q.told(7, 3));
        assert!(q.untold(7, write, 3));
        assert_eq!(q.slots[&7].due, 10);
        assert_eq!(q.checked(7).expect("waits").3, looks);
        assert!(!q.untold(7, write, 3), "told once, put back once");
        // Brought forward to 8, looked at at 10 (it was due then anyway).
        assert!(q.told(7, 8));
        assert!(!q.untold(7, write, 10));
        assert_eq!(q.slots[&7].due, 8, "as the look left it: the pass goes on with it as with a plain look");
        // A slot written again meanwhile is another write: not put back.
        assert!(q.told(7, 4));
        q.written(7, 5, 6, false);
        assert!(!q.untold(7, write, 5));
        assert!(!q.was_told(7), "a write starts it afresh");
    }

    /// A recheck after an upload (the look found the change) starts the
    /// slot's looks afresh: nothing told is left over to put a later look
    /// back.
    #[test]
    fn an_upload_after_a_told_look_leaves_nothing_told() {
        let mut q = TextureQueue::default();
        let write = uploaded_whole(&mut q, 7, 40);
        assert!(q.told(7, 3));
        assert!(q.was_told(7));
        // Found changed at 3: uploaded, looked at again from 7.
        q.recheck(7, write, 7, (0x1000, 0x2000), 6, 0, 3, false);
        assert!(!q.was_told(7));
        assert!(!q.untold(7, write, 7));
        assert_eq!(q.slots[&7].due, 7, "not put back to 40");
    }

    /// A slot held back for want of room is not brought forward.
    #[test]
    fn a_held_slot_is_not_told() {
        let mut q = TextureQueue::default();
        let write = uploaded_whole(&mut q, 7, 10);
        q.hold(7, write, 30);
        assert!(!q.told(7, 3));
        assert_eq!(q.slots[&7].due, 30);
    }

    /// The written parts of a kernel's answer as byte ranges: runs of parts,
    /// runs that touch across pages made one.
    #[test]
    fn written_parts_make_runs() {
        assert_eq!(runs(&[(1, 0b0110)], 16, 1), [(17, 19)]);
        assert_eq!(runs(&[(1, 0b1000_0000_0000_0001)], 16, 1), [(16, 17), (31, 32)]);
        // The last part of page 1 and the first of page 2 touch.
        assert_eq!(runs(&[(1, 0x8000), (2, 0x0001)], 16, 1), [(31, 33)]);
        assert_eq!(runs(&[(1, 0xffff), (3, 0xffff)], 16, 1), [(16, 32), (48, 64)]);
        assert!(runs(&[(1, 0)], 16, 1).is_empty());
    }
}
