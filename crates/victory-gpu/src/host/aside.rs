//! Work for a list that a thread of ours does while the title records on:
//! the pass over the heap's buffer views (`crate::draw`), which took 12 to 17
//! ms of one recording thread at the frame's first list that needs it, with
//! the submission of that list, and of those behind it, waiting.
//! `VICTORY_HEAP_PASS_ASIDE=0`: done where it is needed, as before.
//!
//! What it finds are refreshes of host copies, which are steps of the list
//! for its submission, and what it makes are descriptors, which the card
//! reads when the list runs: both are there when the list is closed
//! (`HostList::close` waits), and the refreshes stand at the place in the
//! list's steps where the pass was begun.
//!
//! With `VICTORY_COMING_AT_SUBMIT=1` they are put among the steps when the
//! list is submitted, not when it is closed: the close's wait held the
//! translating thread and the lists behind it. With `VICTORY_SWEEP_FIRST=1`
//! (which takes them at submission too) they go to the first list **given
//! to the card** in a frame that picks views from the heap ([`Sweeps`]), not
//! to the list that began the pass. The pass is begun by whichever list is
//! translated first, and lists are translated on many threads, in no order:
//! the first list submitted that reads the title's scene buffers through the
//! heap then runs on what they held a frame or two before, while a later
//! list of the same frame sees them new (in another tree's recording of
//! 1,148 frames the right list had them in 648; objects vanished for a
//! frame). Both off unless set; how often the list that began the pass was
//! not the first submitted is counted either way ([`log`]).

use super::*;

/// A host copy, and the title memory of it (from, to).
pub(crate) type Refresh = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// What is being found, until it is. (Shared: with [`sweep_first`] a pass's
/// refreshes may go to another list than the one that began it.)
pub(crate) struct Coming(Mutex<Option<std::sync::Arc<Vec<Refresh>>>>, std::sync::Condvar);

/// Since the last frame line: microseconds lists waited at their close (or
/// at their submission, [`at_submit`]).
pub(crate) static WAITED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Coming {
    /// What was found.
    pub(crate) fn wait(&self) -> std::sync::Arc<Vec<Refresh>> {
        let began = std::time::Instant::now();
        let _waiting = crate::timeline::span("a list's close waits for the heap's views");
        let mut found = self.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(found) = found.as_ref() {
                WAITED.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                return found.clone();
            }
            found = self.1.wait(found).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn found(&self, what: Vec<Refresh>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::sync::Arc::new(what));
        self.1.notify_all();
    }

    /// What was found, if it was by now.
    fn now(&self) -> Option<std::sync::Arc<Vec<Refresh>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A switch off unless set, read once; in diagnostics builds also through
/// `VICTORY_AB`.
macro_rules! off_unless_set {
    ($name:literal) => {{
        #[cfg(feature = "diagnostics")]
        if let Some(on) = crate::ab::pick($name) {
            return on;
        }
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| crate::switch::on($name))
    }};
}

/// Whether what the pass finds goes to the first list of a frame that picks
/// views from the heap, in the order of the submissions
/// (`VICTORY_SWEEP_FIRST=1`; off unless set).
pub(crate) fn sweep_first() -> bool {
    off_unless_set!("VICTORY_SWEEP_FIRST")
}

/// Whether what the pass finds is put among a list's steps when it is
/// submitted, not when it is closed (`VICTORY_COMING_AT_SUBMIT=1`, or
/// [`sweep_first`], which needs it; off unless set).
pub(crate) fn at_submit() -> bool {
    sweep_first() || coming_at_submit()
}

fn coming_at_submit() -> bool {
    off_unless_set!("VICTORY_COMING_AT_SUBMIT")
}

type Key = (usize, u64, u64);

fn key(r: &Refresh) -> Key {
    (std::sync::Arc::as_ptr(&r.0) as usize, r.1, r.2)
}

/// The passes over a heap's buffer views, and what the frame being submitted
/// was given of them.
#[derive(Default)]
struct Sweeps {
    /// The heap, the pass begun last and the one before it.
    heap: usize,
    newest: Option<std::sync::Arc<Coming>>,
    before: Option<std::sync::Arc<Coming>>,
    /// The frame (by the presents so far) and what its lists were given.
    frame: Option<u64>,
    placed: std::collections::HashSet<Key, std::hash::BuildHasherDefault<AddressHash>>,
}

impl Sweeps {
    /// A pass over `heap` begins.
    fn begun(&mut self, heap: usize, coming: &std::sync::Arc<Coming>) {
        if self.heap != heap {
            *self = Sweeps { heap, ..Default::default() };
        }
        self.before = self.newest.replace(coming.clone());
    }

    /// The pass a frame's first list takes: the newest if it has ended, or
    /// the one the list itself began, or the one before; else the newest has
    /// to be waited for.
    fn pass(&self, own: Option<&std::sync::Arc<Coming>>) -> Option<std::sync::Arc<Coming>> {
        let ended = |c: &&std::sync::Arc<Coming>| c.now().is_some();
        let newest = self.newest.as_ref().filter(ended);
        newest.or(own).or(self.before.as_ref().filter(ended)).or(self.newest.as_ref()).cloned()
    }

    /// A list that picks views of `heap` is submitted in `frame`; `own`: the
    /// pass it began, if it did. The pass whose refreshes it is given, and
    /// whether it is the first of the frame.
    fn turn(
        &mut self,
        frame: u64,
        heap: usize,
        own: Option<&std::sync::Arc<Coming>>,
    ) -> Option<(std::sync::Arc<Coming>, bool)> {
        if self.heap != heap {
            // (Another heap than the passes are of: its own alone.)
            return own.map(|own| (own.clone(), true));
        }
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            self.placed.clear();
            return self.pass(own).map(|pass| (pass, true));
        }
        own.map(|own| (own.clone(), false))
    }

    /// Of `found`, what the frame's lists were not given yet.
    fn rest(&mut self, found: &[Refresh]) -> Vec<Refresh> {
        found.iter().filter(|r| self.placed.insert(key(r))).cloned().collect()
    }
}

static SWEEPS: Mutex<Option<Sweeps>> = Mutex::new(None);
/// Presents so far.
static SHOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Since the last frame line: frames' first lists given the refreshes, those
/// of them that had not begun a pass themselves, the refreshes given to them,
/// and refreshes later lists of theirs were given besides.
static GIVEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// Whatever the switch: since the last frame line, frames' first lists
/// submitted that pick from the heap, those of them that had not begun the
/// pass, and lists that began it and were not their frame's first
/// submitted that picks (without [`sweep_first`] the pass's refreshes go up
/// with that later list).
static ORDER: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// The frame (by [`SHOWN`], plus one) whose first list that picks was
/// submitted already.
static FIRST_OF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A frame is shown: the submissions from here on are the next one's.
pub(crate) fn shown() {
    SHOWN.fetch_add(1, Ordering::Relaxed);
}

/// A list that picks views from the heap is submitted; `began`: whether it
/// began a pass that it still holds. Counted for the line ([`ORDER`]).
pub(crate) fn submitted(began: bool) {
    let frame = SHOWN.load(Ordering::Relaxed) + 1;
    let first = FIRST_OF.swap(frame, Ordering::Relaxed) != frame;
    if first {
        ORDER[0].fetch_add(1, Ordering::Relaxed);
        ORDER[1].fetch_add(u64::from(!began), Ordering::Relaxed);
    } else if began {
        ORDER[2].fetch_add(1, Ordering::Relaxed);
    }
}

/// As [`begin`], of the pass over the buffer views of the heap at `heap`;
/// with [`sweep_first`] the pass is one of those a frame's first list can be
/// given.
pub(crate) fn sweep(heap: usize, work: impl FnOnce() -> Vec<Refresh> + Send + 'static) -> std::sync::Arc<Coming> {
    if !sweep_first() {
        return begin(work);
    }
    // (Known before it can end, and in the order they run.)
    let mut sweeps = SWEEPS.lock().unwrap_or_else(|e| e.into_inner());
    let coming = begin(work);
    sweeps.get_or_insert_with(Default::default).begun(heap, &coming);
    coming
}

/// The refreshes a list that picks views of the heap at `heap` is given as it
/// is submitted. `own`: the pass it began, if it did.
pub(crate) fn given(heap: usize, own: Option<&std::sync::Arc<Coming>>) -> Vec<Refresh> {
    let turn = {
        let mut sweeps = SWEEPS.lock().unwrap_or_else(|e| e.into_inner());
        sweeps.get_or_insert_with(Default::default).turn(SHOWN.load(Ordering::Relaxed), heap, own)
    };
    let Some((pass, first)) = turn else {
        return Vec::new();
    };
    // (Not under the lock: lists that begin passes take it.)
    let found = pass.wait();
    let mut sweeps = SWEEPS.lock().unwrap_or_else(|e| e.into_inner());
    let out = sweeps.get_or_insert_with(Default::default).rest(&found);
    if first {
        GIVEN[0].fetch_add(1, Ordering::Relaxed);
        GIVEN[1].fetch_add(u64::from(own.is_none()), Ordering::Relaxed);
        GIVEN[2].fetch_add(out.len() as u64, Ordering::Relaxed);
    } else {
        GIVEN[3].fetch_add(out.len() as u64, Ordering::Relaxed);
    }
    out
}

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn log(frames: f64) {
    let [lists, other, late] = ORDER.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    if lists > 0.0 {
        tracing::info!(
            "the heap pass, per frame: {lists:.2} first lists submitted that pick from the heap, {other:.2} of them had not \
             begun the pass; {late:.2} lists that began it were not their frame's first submitted (without VICTORY_SWEEP_FIRST \
             the refreshes went up with those)"
        );
    }
    let [first, moved, refreshes, more] = GIVEN.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    if first > 0.0 {
        tracing::info!(
            "the heap's buffers, per frame (VICTORY_SWEEP_FIRST): brought up to date with the first list submitted that picks from it \
             {first:.2} times, {refreshes:.0} of them ({moved:.2} where another list had begun the pass); {more:.1} more with later lists"
        );
    }
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_PASS_ASIDE").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

/// `work` begins on the thread for it, one after another; here and now if
/// there is no such thread.
pub(crate) fn begin(work: impl FnOnce() -> Vec<Refresh> + Send + 'static) -> std::sync::Arc<Coming> {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let coming = std::sync::Arc::new(Coming(Mutex::new(None), std::sync::Condvar::new()));
    let told = coming.clone();
    let job: Job = Box::new(move || {
        // (However it ends, the list that waits goes on.)
        let _aside = crate::timeline::span("beside: the heap's views");
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_default();
        told.found(found);
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-aside".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("victory-aside");
                // (The submitting thread waits for its pass at the lists' close.)
                let mut priority = crate::cores::Priority::new();
                jobs.into_iter().for_each(|job| {
                    priority.keep();
                    job()
                })
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    coming
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn pass(what: Option<Vec<Refresh>>) -> Arc<Coming> {
        let coming = Arc::new(Coming(Mutex::new(None), std::sync::Condvar::new()));
        if let Some(what) = what {
            coming.found(what);
        }
        coming
    }

    /// Whichever list began the pass, a frame's first list that picks is
    /// given the refreshes, one time, and a pass not ended is not waited for
    /// while there is one that has.
    #[test]
    fn the_first_list_of_a_frame_is_given_the_refreshes() {
        let same = |a: Option<(Arc<Coming>, bool)>, b: &Arc<Coming>, first: bool| {
            a.is_some_and(|(c, f)| Arc::ptr_eq(&c, b) && f == first)
        };
        let mut sweeps = Sweeps::default();
        // Nothing begun: nothing given.
        assert!(sweeps.turn(0, 7, None).is_none());
        let one = pass(Some(Vec::new()));
        sweeps.begun(7, &one);
        // Frame 1: the first list had begun none, the one behind it had.
        assert!(same(sweeps.turn(1, 7, None), &one, true));
        assert!(sweeps.turn(1, 7, None).is_none());
        assert!(same(sweeps.turn(1, 7, Some(&one)), &one, false));
        // Frame 2: the pass is still running. What ended before it does...
        let two = pass(None);
        sweeps.begun(7, &two);
        assert!(same(sweeps.turn(2, 7, None), &one, true));
        // ...but a list that began it is given that one, as before.
        assert!(same(sweeps.turn(3, 7, Some(&two)), &two, true));
        // It has ended: the newest, whoever began it.
        two.found(Vec::new());
        assert!(same(sweeps.turn(4, 7, Some(&one)), &two, true));
        // Another heap's list: its own alone, and the frame's turn is kept.
        let other = pass(None);
        assert!(sweeps.turn(5, 8, None).is_none());
        assert!(same(sweeps.turn(5, 8, Some(&other)), &other, true));
        assert!(same(sweeps.turn(5, 7, None), &two, true));
        // The first pass ever is waited for.
        let mut sweeps = Sweeps::default();
        let first = pass(None);
        sweeps.begun(7, &first);
        assert!(same(sweeps.turn(1, 7, None), &first, true));
        // A pass over another heap: the old ones are none of its.
        sweeps.begun(9, &pass(None));
        assert!(sweeps.before.is_none());
    }

    /// What one pass found is given to a frame's lists once: a later list
    /// of the same frame that began the pass gets only what the first did
    /// not, and the next frame starts over.
    #[test]
    fn a_frames_lists_are_given_each_refresh_once() {
        let data = Box::leak(vec![0u8; 1 << 16].into_boxed_slice()).as_mut_ptr();
        let copy = crate::shadow::Shadow::unbacked(0x10_0000, data, 1 << 16, false);
        // (Never let go: it has no buffer behind it.)
        std::mem::forget(copy.clone());
        let found = vec![(copy.clone(), 0x1000, 0x2000), (copy.clone(), 0x3000, 0x3100)];
        let mut sweeps = Sweeps::default();
        sweeps.frame = Some(1);
        assert_eq!(sweeps.rest(&found).len(), 2);
        assert!(sweeps.rest(&found).is_empty());
        let one = pass(Some(found.clone()));
        sweeps.begun(7, &one);
        assert!(sweeps.turn(2, 7, None).is_some());
        assert_eq!(sweeps.rest(&found).len(), 2);
    }

    /// Whatever the switch, the line says how often a frame's first list
    /// submitted that picks from the heap had not begun the pass, and how
    /// often the one that had came later.
    #[test]
    fn the_order_of_submissions_is_counted() {
        let at = |i: usize| ORDER[i].load(Ordering::Relaxed);
        let before = [at(0), at(1), at(2)];
        shown();
        // The first of a frame had not begun it; the one that had, later.
        submitted(false);
        submitted(true);
        // (Other tests may count too: at least these.)
        assert!(at(0) > before[0] && at(1) > before[1] && at(2) > before[2]);
    }

    #[test]
    fn what_is_found_is_waited_for_and_a_panic_lets_the_list_go_on() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let coming = begin(move || {
            let _ = wait.recv();
            Vec::new()
        });
        assert!(coming.0.lock().unwrap().is_none());
        go.send(()).unwrap();
        assert!(coming.wait().is_empty());
        assert!(begin(|| panic!("a panic of the work")).wait().is_empty());
        assert!(begin(Vec::new).wait().is_empty());
    }
}
