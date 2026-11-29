//! Diagnostics: what the submitting thread's "asking the write watch" is
//! made of (the split line, `crate::host`): the kernel askings it made and
//! the 4 KiB pages they covered, the kernel's time, our walk over the
//! answers and the noting of them in the journal, the wait to hold what is
//! asked about, and the choosing of what can be asked (the ranges known by
//! their bits or refused as views left out). What the line's part has beyond
//! these is the rest (the journal's locks, the guards, the spread).
//!
//! Only what the submitting thread does itself while its asking is under
//! way ([`SubmitAsking`]) is counted: an asking spread over other threads
//! (`VICTORY_ASK_SPREAD`) or begun on a thread of its own
//! (`VICTORY_ASK_FIRST`) is the wait for them there.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Kernel askings, 4 KiB pages they covered, nanoseconds in the kernel,
/// nanoseconds of our walk over the answers, of the noting in the journal,
/// of the wait to hold, of the choosing of what to ask.
pub(super) const KERNEL: usize = 0;
pub(super) const PAGES: usize = 1;
pub(super) const KERNEL_NS: usize = 2;
pub(super) const WALK_NS: usize = 3;
pub(super) const NOTE_NS: usize = 4;
pub(super) const HOLD_NS: usize = 5;
pub(super) const PIECES_NS: usize = 6;

static PARTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

thread_local! {
    /// The submitting thread's asking is under way on this thread.
    static ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The submitting thread's asking, under way while this lives.
pub(crate) struct SubmitAsking(());

impl SubmitAsking {
    pub(crate) fn begin() -> SubmitAsking {
        ASKING.set(true);
        SubmitAsking(())
    }
}

impl Drop for SubmitAsking {
    fn drop(&mut self) {
        ASKING.set(false);
    }
}

/// Counts `parts` (which, how much) if the submitting thread's asking is
/// under way on this thread.
pub(super) fn tally(parts: &[(usize, u64)]) {
    if !ASKING.get() {
        return;
    }
    for &(i, n) in parts {
        PARTS[i].fetch_add(n, Relaxed);
    }
}

/// Times from its making to its end as part `what` ([`tally`]).
pub(super) struct Timed(usize, std::time::Instant);

impl Timed {
    pub(super) fn new(what: usize) -> Timed {
        Timed(what, std::time::Instant::now())
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        tally(&[(self.0, self.1.elapsed().as_nanos() as u64)]);
    }
}

/// For the split line: what of the asking (`asking_ms` a frame, what the
/// line says of it less the finding of what to ask) is what, per frame.
pub(crate) fn text(frames: f64, asking_ms: f64) -> String {
    let p: Vec<f64> = PARTS.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
    let ms = |i: usize| p[i] / 1e6;
    let known = ms(KERNEL_NS) + ms(WALK_NS) + ms(NOTE_NS) + ms(HOLD_NS) + ms(PIECES_NS);
    format!(
        "; of its asking the write watch ({asking_ms:.1} ms): {:.0} kernel askings over {:.0} pages of 4 KiB ({:.0} MB), {:.1} ms in \
         the kernel's calls, {:.1} our walk over their answers, {:.1} noting them in the journal, {:.1} waiting to hold what is asked \
         about, {:.1} choosing what can be asked, {:.1} the rest",
        p[KERNEL],
        p[PAGES],
        p[PAGES] * 4.0 / 1024.0,
        ms(KERNEL_NS),
        ms(WALK_NS),
        ms(NOTE_NS),
        ms(HOLD_NS),
        ms(PIECES_NS),
        (asking_ms - known).max(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what is done while the submitting thread's asking is under way
    /// is counted, and on that thread alone.
    #[test]
    fn only_the_submitting_threads_asking_is_counted() {
        // (Another test's asking may count meanwhile: a part of our own.)
        let before = PARTS[PIECES_NS].load(Relaxed);
        tally(&[(PIECES_NS, 1 << 40)]);
        {
            let _asking = SubmitAsking::begin();
            std::thread::spawn(|| tally(&[(PIECES_NS, 1 << 41)])).join().unwrap();
            tally(&[(PIECES_NS, 1 << 42)]);
        }
        tally(&[(PIECES_NS, 1 << 43)]);
        let counted = PARTS[PIECES_NS].load(Relaxed) - before;
        assert_eq!(counted >> 40, 1 << 2);
    }
}
