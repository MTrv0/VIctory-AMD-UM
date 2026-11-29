//! What a submission's asking asks about together (`VICTORY_ASK_NEAR=1`; off
//! by default): ranges are joined into one kernel asking only if 512 KiB or
//! less lie between them, not 8 MiB ([`super::runs_of`]); and of the ranges
//! asked about alone, those that lie in another are found in one pass, not
//! each against all ([`not_in_another`]).
//!
//! Why: 8 MiB rested on a call that resets written pages costing 30 to 70
//! microseconds whatever its range. Measured apart from the game (elsewhere,
//! a 16-core PC, twelve processors busy besides): a call costs 0.3 us, and
//! 0.5 us for every MiB it walks (1.1 with every processor busy), so walking
//! 8 MiB that nobody refreshes costs 4 to 9 us to save a call of 0.3. Not
//! measured in the game; believed there 0.1 to 0.4 ms of 3.5 a frame. The
//! frame line says how much is walked between the ranges
//! (`super::alone_line`, diagnostics).
//!
//! What is the same: every range a submission refreshes is asked about
//! either way. What lies between the ranges is asked about by whoever
//! refreshes it: its pages stay written in the kernel's account until then
//! (the test below, with a control that loses marks). A range that lies in
//! another asked alone is asked as part of that one, as before.
//!
//! The bound is read once per asking ([`Pinned`]): the hold of the pages an
//! asking walks and the asking itself must cut the ranges the same way, and
//! `VICTORY_AB` may change the switch between the two.

/// Ranges this close (in 64 KiB pages) are asked about together.
const NEAR_GAP: usize = (512 << 10) / super::PAGE;

/// Whether the near bound is asked for (`VICTORY_ASK_NEAR=1`; `VICTORY_AB`
/// can name it).
fn asked() -> bool {
    #[cfg(test)]
    if let Some(near) = NEAR_IN_TEST.get() {
        return near;
    }
    crate::asked_on!("VICTORY_ASK_NEAR")
}

thread_local! {
    /// The bound pinned for the asking under way on this thread.
    static PINNED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Tests: [`asked`] on this thread, whatever the variable says.
    pub(super) static NEAR_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The bound as it was when made, for every cut of this thread's asking
/// until dropped (an asking made inside another keeps the outer one's).
pub(super) struct Pinned(Option<bool>);

impl Pinned {
    pub(super) fn new() -> Pinned {
        let before = PINNED.get();
        PINNED.set(Some(before.unwrap_or_else(asked)));
        Pinned(before)
    }
}

impl Drop for Pinned {
    fn drop(&mut self) {
        PINNED.set(self.0);
    }
}

/// Whether this thread's asking asks near ([`Pinned`], else as the switch is).
pub(super) fn on() -> bool {
    PINNED.get().unwrap_or_else(asked)
}

/// The gap in 64 KiB pages across which ranges are asked about together.
pub(super) fn gap() -> usize {
    if on() { NEAR_GAP } else { super::AHEAD_GAP }
}

/// Since the last frame line: KiB that askings joined across and nobody
/// asked about (between ranges asked about together).
#[cfg(feature = "diagnostics")]
pub(super) static BETWEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts in [`BETWEEN`] the pages between the pieces (in order) of each of
/// `runs` that nobody asked about.
#[cfg(feature = "diagnostics")]
pub(super) fn count_between(pieces: &[(usize, usize)], runs: &[std::ops::Range<usize>]) {
    let mut between = 0;
    for run in runs.iter().filter(|r| r.len() > 1) {
        let mut last = pieces[run.start].1;
        for p in &pieces[run.start + 1..run.end] {
            between += p.0.saturating_sub(last);
            last = last.max(p.1);
        }
    }
    BETWEEN.fetch_add((between * (super::PAGE >> 10)) as u64, std::sync::atomic::Ordering::Relaxed);
}

/// `ranges` (page ranges) without those that lie in another: what is left to
/// ask about one by one, in order of their starts.
pub(super) fn not_in_another(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    // By start, the longer first: what lies in another lies in one before it.
    ranges.sort_unstable_by_key(|r| (r.0, std::cmp::Reverse(r.1)));
    let mut furthest = 0;
    ranges.retain(|r| {
        let new = r.1 > furthest;
        furthest = furthest.max(r.1);
        new
    });
    ranges
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{NEAR_IN_TEST, not_in_another};
    use windows_sys::Win32::System::Memory::*;

    fn rng(seed: &mut u64, n: usize) -> usize {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (*seed >> 33) as usize % n.max(1)
    }

    #[test]
    fn ranges_in_another_are_left_out_and_no_others() {
        assert_eq!(
            not_in_another(vec![(5, 9), (1, 4), (5, 7), (1, 4), (2, 3), (6, 12), (12, 13)]),
            [(1, 4), (5, 9), (6, 12), (12, 13)]
        );
        let mut seed = 5;
        for _ in 0..2000 {
            let all: Vec<(usize, usize)> = (0..rng(&mut seed, 12))
                .map(|_| {
                    let a = rng(&mut seed, 30);
                    (a, a + 1 + rng(&mut seed, 9))
                })
                .collect();
            let kept = not_in_another(all.clone());
            assert!(all.iter().all(|r| kept.iter().any(|k| k.0 <= r.0 && r.1 <= k.1)), "{all:?} {kept:?}");
            assert!(kept.iter().all(|k| all.contains(k)));
            assert!(
                kept.iter()
                    .enumerate()
                    .all(|(i, k)| kept.iter().enumerate().all(|(j, o)| i == j || !(o.0 <= k.0 && k.1 <= o.1)))
            );
        }
    }

    /// Copies of ranges of write-watched memory of two reservations, brought
    /// up to date by submissions that each refresh some of them, the title
    /// writing anywhere in between (also between the ranges, and what no
    /// submission has asked about for long): every refresh leaves its copy as
    /// the memory is. `lose`: the control, in which pages' marks are taken
    /// from the kernel without being noted. How many refreshes were wrong.
    fn rounds(near: bool, lose: bool, seed: u64) -> usize {
        const N: usize = 24 << 20;
        NEAR_IN_TEST.set(Some(near));
        // SAFETY: fresh reservations, given back at the end.
        let of = || unsafe { VirtualAlloc(std::ptr::null(), N, MEM_RESERVE | MEM_COMMIT | 0x20_0000, PAGE_READWRITE) } as usize;
        let memory = [of(), of()];
        assert!(memory.iter().all(|&m| m != 0));
        // Copies: their range, the bytes (one per 4 KiB), and per 64 KiB page
        // the asking it was taken after.
        struct Copy {
            at: usize,
            pages: usize,
            held: Vec<u8>,
            taken: Vec<u64>,
        }
        let mut seed = seed;
        let mut copies: Vec<Copy> = (0..40)
            .map(|_| {
                let pages = 1 + rng(&mut seed, 24);
                let first = rng(&mut seed, N / PAGE - pages);
                Copy {
                    at: memory[rng(&mut seed, 2)] + first * PAGE,
                    pages,
                    held: vec![0; pages * 16],
                    taken: vec![0; pages],
                }
            })
            .collect();
        let mut wrong = 0;
        for round in 1..120u32 {
            for _ in 0..1 + rng(&mut seed, 40) {
                let at = memory[rng(&mut seed, 2)] + rng(&mut seed, N / 4096) * 4096;
                // SAFETY: inside the reservations.
                unsafe { (at as *mut u8).write_volatile(1 + (round % 250) as u8) };
            }
            let some: Vec<usize> = (0..copies.len()).filter(|_| rng(&mut seed, 4) == 0).collect();
            let ranges: Vec<(usize, usize)> = some.iter().map(|&i| (copies[i].at, copies[i].at + copies[i].pages * PAGE)).collect();
            if lose {
                // SAFETY: as above.
                unsafe { ResetWriteWatch(memory[0] as *const _, N) };
            }
            ask_once(&ranges);
            for &i in &some {
                let c = &mut copies[i];
                let (now, notes) = writes(c.at, c.at + c.pages * PAGE, false).expect("write-watched");
                for (page, w) in notes {
                    let k = page - c.at / PAGE;
                    if w > c.taken[k] {
                        for part in 0..16 {
                            // SAFETY: as above.
                            c.held[k * 16 + part] = unsafe { ((c.at + k * PAGE + part * 4096) as *const u8).read_volatile() };
                        }
                        c.taken[k] = now;
                    }
                }
                // SAFETY: as above.
                let is = (0..c.pages * 16).all(|k| c.held[k] == unsafe { ((c.at + k * 4096) as *const u8).read_volatile() });
                wrong += usize::from(!is);
            }
            ask_once_end();
            ask_ahead_done();
        }
        NEAR_IN_TEST.set(None);
        for m in memory {
            // SAFETY: the reservations made above.
            unsafe { VirtualFree(m as *mut _, 0, MEM_RELEASE) };
        }
        wrong
    }

    #[test]
    fn what_lies_between_the_ranges_asked_about_is_found_by_whoever_refreshes_it() {
        let _one = one_submission();
        for seed in 1..6 {
            assert_eq!(rounds(true, false, seed), 0, "seed {seed}");
            assert_eq!(rounds(false, false, seed), 0, "seed {seed}, as before");
        }
        assert!(rounds(true, true, 9) > 100, "the control");
    }
}
