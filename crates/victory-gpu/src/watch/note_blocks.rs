//! The look at whether a range is unchanged (`super::nothing_new`) answered
//! by 1 MiB blocks (`VICTORY_NOTE_BLOCKS=1`; off unless set, A/B-able by
//! that name with `VICTORY_AB` in diagnostics builds).
//!
//! The journal keeps every page ever found written, and the look walked
//! every note of its range, on every refresh of every copy: some 8,700
//! refreshes a frame here, of which some 7,800 are known to copy nothing
//! (standing in the city, 4K, run diag1). Here each block of 1 MiB keeps the
//! newest note any of its pages has ([`NOTE_MAX`]), read with no lock; a
//! block whose newest note is no newer than the least of what the copy took
//! there is passed over, and only the others' notes are walked.
//!
//! Why it is the same answer: a page's note only goes up, and its block's
//! newest note is raised before the note goes in and never lowered; so every
//! note of a block's pages is at most the block's newest, and a block whose
//! newest is at most the least of what the copy took there has no note newer
//! than what the copy took at any of its pages. A note taken out of the
//! journal leaves the block's newest as it was: it can only be too high,
//! which walks the block (the old answer), never too low. A look that reads a
//! block while a note of it is going in is as a look made before that note,
//! which a look under the part's lock could be too (it may come before the
//! noting thread takes the lock).
//!
//! What it costs: a table of a pointer per 4 GiB of the address space (256
//! KiB), and 32 KiB per 4 GiB of it that holds a page ever noted, made when
//! first noted and never freed; none of it is made unless the switch is set
//! or named by `VICTORY_AB` (the blocks are kept from the first note then,
//! so a phase that turns it on finds them whole).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use super::Notes;

/// Pages of `super::PAGE` to a block of [`NOTE_MAX`], as a shift: 16, 1 MiB.
const NOTE_BLOCK_SHIFT: u32 = 4;

/// Per 1 MiB block of title memory, the highest note any of its pages has in
/// the journal (0: none), raised as notes go in and never lowered.
static NOTE_MAX: NoteMax = NoteMax(OnceLock::new());

/// See [`NOTE_MAX`]: in pieces of 4 GiB, made when first noted, never freed;
/// the table of pieces itself made at the first note.
struct NoteMax(OnceLock<Box<[AtomicPtr<NoteMaxPiece>]>>);

type NoteMaxPiece = [AtomicU64; NoteMax::BLOCKS];

impl NoteMax {
    /// Blocks of a piece: 4 GiB.
    const BLOCKS: usize = 1 << 12;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    fn raise(&self, block: usize, note: u64) {
        use Ordering::{AcqRel, Acquire, Release};
        let table = self.0.get_or_init(|| (0..NoteMax::PIECES).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect());
        let Some(place) = table.get(block / NoteMax::BLOCKS) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<NoteMaxPiece> = Box::new([const { AtomicU64::new(0) }; NoteMax::BLOCKS]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[block % NoteMax::BLOCKS] };
        if at.load(Acquire) < note {
            at.fetch_max(note, Release);
        }
    }

    /// The block's newest note; `u64::MAX` outside the address space (so it
    /// is walked). Nothing noted at all: 0.
    fn get(&self, block: usize) -> u64 {
        let Some(table) = self.0.get() else {
            return 0;
        };
        let Some(place) = table.get(block / NoteMax::BLOCKS) else {
            return u64::MAX;
        };
        // SAFETY: null, or a piece, which is never freed.
        match unsafe { place.load(Ordering::Acquire).as_ref() } {
            Some(piece) => piece[block % NoteMax::BLOCKS].load(Ordering::Acquire),
            None => 0,
        }
    }
}

/// Whether a look at an unchanged range passes over the blocks nothing newer
/// was noted in (`VICTORY_NOTE_BLOCKS=1`; unset: every note of the range is
/// walked, as before).
pub(crate) fn note_blocks() -> bool {
    crate::asked_on!("VICTORY_NOTE_BLOCKS")
}

/// Whether the blocks are kept: the switch is set, or `VICTORY_AB` may turn
/// it on in a later phase. [`note_blocks`] is never on without this.
fn kept() -> bool {
    static KEPT: OnceLock<bool> = OnceLock::new();
    *KEPT.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_NOTE_BLOCKS").is_some() {
            return true;
        }
        cfg!(test) || std::env::var_os("VICTORY_NOTE_BLOCKS").is_some_and(|v| v == "1")
    })
}

/// Page `page` is about to be noted at `note` (`super::Shard::note`): its
/// block's newest is raised first.
pub(super) fn raise(page: usize, note: u64) {
    if kept() {
        NOTE_MAX.raise(page >> NOTE_BLOCK_SHIFT, note);
    }
}

/// Whether no note of pages `[first, last)` is newer than what the copy took
/// each at (`taken`, from `first` on) or `ranged` for all of them: the walk
/// of every note, or with the switch block by block. Timed and counted for
/// the frame line in diagnostics builds.
pub(super) fn unwritten(notes: &Notes, first: usize, last: usize, taken: &[u64], ranged: u64) -> bool {
    #[cfg(feature = "diagnostics")]
    let started = looks::timed().then(std::time::Instant::now);
    let same = if note_blocks() {
        let (same, skipped, walked) = unwritten_by_blocks(notes, first, last, taken, ranged);
        #[cfg(feature = "diagnostics")]
        looks::blocks(same, skipped, walked);
        #[cfg(not(feature = "diagnostics"))]
        let _ = (skipped, walked);
        same
    } else {
        notes.each(first, last, |page, write| write <= taken[page - first].max(ranged))
    };
    #[cfg(feature = "diagnostics")]
    looks::looked(started);
    same
}

/// [`unwritten`] block by block ([`NOTE_MAX`]): a block whose newest note is
/// no newer than the least the copy took there is passed over; the others'
/// notes are walked. The answer, and how many blocks were passed over and
/// walked.
fn unwritten_by_blocks(notes: &Notes, first: usize, last: usize, taken: &[u64], ranged: u64) -> (bool, u64, u64) {
    let (mut skipped, mut walked) = (0, 0);
    let mut page = first;
    let same = loop {
        if page >= last {
            break true;
        }
        let block = page >> NOTE_BLOCK_SHIFT;
        let end = ((block + 1) << NOTE_BLOCK_SHIFT).min(last);
        let most = NOTE_MAX.get(block);
        let here = &taken[page - first..end - first];
        let least = here.iter().copied().min().unwrap_or(0).max(ranged);
        if most <= least {
            skipped += 1;
        } else {
            walked += 1;
            if !notes.each(page, end, |p, write| write <= taken[p - first].max(ranged)) {
                break false;
            }
        }
        page = end;
    };
    (same, skipped, walked)
}

/// For the frame lines (`super::port_guard_line`): the looks per frame.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    looks::line(frames);
}

/// The counts of the frame line, diagnostics builds only.
#[cfg(feature = "diagnostics")]
mod looks {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Since the last frame line: looks that got as far as the notes, of
    /// them answered by the blocks alone, blocks passed over, blocks walked;
    /// and of looks timed (one in [`TIMED`]), how many and their nanoseconds,
    /// on the submitting thread and on others.
    static LOOKS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    const NOTES: usize = 0;
    const BY_BLOCKS: usize = 1;
    const SKIPPED: usize = 2;
    const WALKED: usize = 3;
    const TIMED_LINE: usize = 4;
    const NS_LINE: usize = 5;
    const TIMED_OTHER: usize = 6;
    const NS_OTHER: usize = 7;
    /// One look in so many is timed.
    const TIMED: u64 = 16;

    thread_local! {
        /// The first four of [`LOOKS`] of this thread not added in yet: added
        /// every [`TIMED`] looks, not one shared word written by every look
        /// of every thread. And the looks of this thread, for the timing.
        static HERE: std::cell::Cell<([u64; 4], u64)> = const { std::cell::Cell::new(([0; 4], 0)) };
        static ON_LANE: bool = std::thread::current().name() == Some("victory-submit");
    }

    fn count(what: usize, n: u64) {
        HERE.with(|c| {
            let (mut v, k) = c.get();
            v[what] += n;
            c.set((v, k));
        });
    }

    /// A look begins: whether it is one of those timed.
    pub(super) fn timed() -> bool {
        count(NOTES, 1);
        HERE.with(|c| {
            let (v, k) = c.get();
            let k = k.wrapping_add(1);
            c.set((v, k));
            k.is_multiple_of(TIMED)
        })
    }

    /// What a look by the blocks found.
    pub(super) fn blocks(same: bool, skipped: u64, walked: u64) {
        count(SKIPPED, skipped);
        count(WALKED, walked);
        if same && walked == 0 {
            count(BY_BLOCKS, 1);
        }
    }

    /// A look ended (`started`: when, if it was timed): its time counted,
    /// and this thread's counts added in.
    pub(super) fn looked(started: Option<std::time::Instant>) {
        let Some(started) = started else {
            return;
        };
        let ns = started.elapsed().as_nanos() as u64;
        let (timed, sum) = if ON_LANE.with(|l| *l) { (TIMED_LINE, NS_LINE) } else { (TIMED_OTHER, NS_OTHER) };
        LOOKS[timed].fetch_add(1, Relaxed);
        LOOKS[sum].fetch_add(ns, Relaxed);
        let v = HERE.with(|c| {
            let (v, k) = c.get();
            c.set(([0; 4], k));
            v
        });
        for (i, n) in v.into_iter().enumerate() {
            if n != 0 {
                LOOKS[i].fetch_add(n, Relaxed);
            }
        }
    }

    pub(super) fn line(frames: f64) {
        let n: Vec<u64> = LOOKS.iter().map(|c| c.swap(0, Relaxed)).collect();
        if n[NOTES] == 0 {
            return;
        }
        let per = |i: usize| n[i] as f64 / frames;
        let mean_us = |timed: usize, ns: usize| if n[timed] == 0 { 0.0 } else { n[ns] as f64 / n[timed] as f64 / 1e3 };
        let (line_us, other_us) = (mean_us(TIMED_LINE, NS_LINE), mean_us(TIMED_OTHER, NS_OTHER));
        // Looks on each side: those timed, times the sampling.
        let line_looks = per(TIMED_LINE) * TIMED as f64;
        let other_looks = per(TIMED_OTHER) * TIMED as f64;
        tracing::info!(
            "looks at unchanged ranges per frame (VICTORY_NOTE_BLOCKS is {}): {:.0} reached the journal's notes, {:.0} of them answered \
             by the 1 MiB blocks' newest notes alone; {:.0} blocks passed over, {:.0} walked note by note; on the submitting thread \
             about {:.0} looks, {:.2} us each, {:.2} ms; on the threads beside it about {:.0} looks, {:.2} us each, {:.2} ms (A/B with \
             VICTORY_AB=<s>,VICTORY_NOTE_BLOCKS for the ms saved)",
            if super::note_blocks() { "on" } else { "off" },
            per(NOTES),
            per(BY_BLOCKS),
            per(SKIPPED),
            per(WALKED),
            line_looks,
            line_us,
            line_looks * line_us / 1e3,
            other_looks,
            other_us,
            other_looks * other_us / 1e3,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{PAGE, WHOLE};

    /// Pages of a test alone, at a block's start (the blocks' newest notes
    /// are the process's: each test keeps to its own addresses).
    fn base(at: usize) -> usize {
        (at / PAGE) & !((1 << NOTE_BLOCK_SHIFT) - 1)
    }

    fn next(seed: &mut u64, n: u64) -> u64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) % n
    }

    /// Random notes, copies' takings and ranges: the look block by block
    /// answers as the walk of every note does (the switch on and off over
    /// the same notes), passes over blocks whose notes are all old, and
    /// stays right when notes are taken out (the blocks keep their newest,
    /// which only walks them).
    #[test]
    fn the_blocks_answer_as_the_walk_of_every_note() {
        let mut seed = 0x51ed_270b_u64;
        let base = base(0x6f00_0000_0000);
        let mut notes = Notes::new();
        let span = 200usize;
        let (mut skipped_any, mut walked_any, mut crossed, mut removed) = (false, false, 0, 0);
        for round in 0..4000u64 {
            for _ in 0..next(&mut seed, 4) {
                let page = base + next(&mut seed, span as u64) as usize;
                notes.note(page, WHOLE, 1 + round * 4 + next(&mut seed, 4));
            }
            // Now and then a note taken out of the journal.
            if next(&mut seed, 16) == 0 {
                let page = base + next(&mut seed, span as u64) as usize;
                if notes.shard_mut(page).written.remove(&page).is_some() {
                    removed += 1;
                }
            }
            // Every third range across a block's edge.
            let (first, last) = if round % 3 == 0 {
                let edge = base + ((1 + next(&mut seed, (span >> NOTE_BLOCK_SHIFT) as u64 - 1) as usize) << NOTE_BLOCK_SHIFT);
                (edge - 1 - next(&mut seed, 20) as usize, edge + 1 + next(&mut seed, 20) as usize)
            } else {
                let first = base + next(&mut seed, span as u64) as usize;
                (first, (first + 1 + next(&mut seed, 48) as usize).min(base + span))
            };
            if first >> NOTE_BLOCK_SHIFT != (last - 1) >> NOTE_BLOCK_SHIFT {
                crossed += 1;
            }
            let ranged = if next(&mut seed, 3) == 0 { 0 } else { round * 4 + next(&mut seed, 8) };
            let taken: Vec<u64> =
                (first..last).map(|_| if next(&mut seed, 5) == 0 { 0 } else { round * 4 + next(&mut seed, 12) }).collect();
            let off = notes.each(first, last, |p, w| w <= taken[p - first].max(ranged));
            let (on, skipped, walked) = unwritten_by_blocks(&notes, first, last, &taken, ranged);
            skipped_any |= skipped > 0;
            walked_any |= walked > 0;
            assert_eq!(on, off, "round {round}: pages {first:#x}..{last:#x}, ranged {ranged}");
        }
        assert!(skipped_any && walked_any, "blocks passed over {skipped_any}, walked {walked_any}");
        assert!(crossed > 1000 && removed > 50, "{crossed} ranges across an edge, {removed} notes taken out");
    }

    /// A note newer than the copy took, in the last page of a block or the
    /// first of the next, is found whichever block the range starts in; and
    /// a note taken out leaves its block walked, never passed over.
    #[test]
    fn a_note_at_a_blocks_edge_is_found_and_one_taken_out_is_walked() {
        let base = base(0x6f10_0000_0000);
        let edge = base + (1 << NOTE_BLOCK_SHIFT);
        let mut notes = Notes::new();
        notes.note(base + 2, WHOLE, 5);
        notes.note(edge - 1, WHOLE, 9);
        let (first, last) = (base, edge + 4);
        let taken = vec![6u64; last - first];
        // The note at 9 is newer than 6: changed, either way.
        assert!(!notes.each(first, last, |p, w| w <= taken[p - first]));
        assert!(!unwritten_by_blocks(&notes, first, last, &taken, 0).0);
        // From the next block on nothing was noted: passed over.
        assert_eq!(unwritten_by_blocks(&notes, edge, last, &taken[edge - first..], 0), (true, 1, 0));
        notes.note(edge, WHOLE, 9);
        assert!(!unwritten_by_blocks(&notes, edge, last, &taken[edge - first..], 0).0);
        // Taken out: unchanged, and its block walked (its newest stays 9).
        notes.shard_mut(edge).written.remove(&edge);
        assert_eq!(unwritten_by_blocks(&notes, edge, last, &taken[edge - first..], 0), (true, 0, 1));
        // A copy that took everything after 9 passes over both blocks.
        assert_eq!(unwritten_by_blocks(&notes, first, last, &vec![9; last - first], 0), (true, 2, 0));
        assert_eq!(unwritten_by_blocks(&notes, first, last, &taken, 9), (true, 2, 0));
    }

    /// A block's newest note is never below a note of its pages, and is
    /// never lowered.
    #[test]
    fn a_blocks_newest_note_only_goes_up() {
        let block = base(0x6f20_0000_0000) >> NOTE_BLOCK_SHIFT;
        assert_eq!(NOTE_MAX.get(block), 0);
        NOTE_MAX.raise(block, 7);
        NOTE_MAX.raise(block, 3);
        assert_eq!(NOTE_MAX.get(block), 7);
        NOTE_MAX.raise(block, 8);
        assert_eq!(NOTE_MAX.get(block), 8);
        assert_eq!(NOTE_MAX.get(block + 1), 0);
        assert_eq!(NOTE_MAX.get(usize::MAX >> NOTE_BLOCK_SHIFT), u64::MAX, "outside the address space: walked");
    }
}
