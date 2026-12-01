//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

mod cost;
pub(crate) use cost::{Cost, locked, read_locked, timed, write_locked};

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            recording.queued_us.store(crate::host::now_us().max(1), Relaxed);
            held(&READY).push_back(recording.clone());
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
/// Recordings the title submitted that wait to be translated, in the order
/// it submitted them: taken before any in [`READY`] (with [`urgent`]). The
/// submitting thread stands at the first of them; a list still being
/// recorded can wait. (Taken only under [`READY`]'s lock.)
static URGENT: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
/// Recordings moved ahead since the last line ([`hurry`]).
static HURRIED: AtomicU64 = AtomicU64::new(0);

/// Whether a submitted list waiting for a thread goes before those still
/// being recorded (`VICTORY_THIN_URGENT=1`; off unless set; `VICTORY_AB` can
/// flip it while the title runs). Off: in the order their words came.
fn urgent() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_THIN_URGENT") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_URGENT").is_some_and(|v| v != "0"))
}

/// The title submitted `recording`: if it waits among [`READY`], it is
/// translated before them (with [`urgent`]).
fn hurry(recording: &Arc<Recording>) {
    if !urgent() {
        return;
    }
    let mut ready = held(&READY);
    if move_ahead(&mut ready, &mut held(&URGENT), recording) {
        HURRIED.fetch_add(1, Relaxed);
    }
}

/// Moves `recording` from `ready` to the end of `urgent` if it is there.
fn move_ahead(ready: &mut VecDeque<Arc<Recording>>, urgent: &mut VecDeque<Arc<Recording>>, recording: &Arc<Recording>) -> bool {
    let Some(at) = ready.iter().position(|r| Arc::ptr_eq(r, recording)) else {
        return false;
    };
    let Some(r) = ready.remove(at) else { return false };
    urgent.push_back(r);
    true
}
static WORK: Condvar = Condvar::new();
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the last line, of recordings translated to their end: those that
/// were still being translated when the title submitted them, the
/// microseconds from the submit to their end (summed, and the most), and
/// the most microseconds one recording took to translate (one thread at a
/// time: a long list is a chain no number of threads shortens).
static LATE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A recording took `busy` microseconds to translate and was submitted at
/// `submitted` (0: not yet); it is translated now.
fn late(busy: u64, submitted: u64) {
    LATE[3].fetch_max(busy, Relaxed);
    if submitted == 0 {
        return;
    }
    let after = crate::host::now_us().saturating_sub(submitted);
    LATE[0].fetch_add(1, Relaxed);
    LATE[1].fetch_add(after, Relaxed);
    LATE[2].fetch_max(after, Relaxed);
}

/// Threads that translate lists, when `VICTORY_THIN_THREADS` does not say:
/// 8, as measured since `VICTORY_THIN` came in; and as many as the switch
/// [`more`] adds: two thirds of the logical processors, 8 to 16 (10 on a
/// processor of 16).
const THREADS: usize = 8;
fn threads_with_more(processors: usize) -> usize {
    (processors * 2 / 3).clamp(THREADS, 16)
}

/// Whether the threads past [`THREADS`] translate too (`VICTORY_THIN_MORE=1`;
/// off unless set; `VICTORY_AB` can flip it while the title runs). Why: the
/// submitting thread waits for every list of a submission to be translated,
/// and eight threads may be what a frame stands at when many lists are
/// ready at once ("at lists not translated yet" on the submitting thread's
/// frame line, against the lateness on [`line`]'s). A recording is still
/// translated by one thread at a time, in order, so what can go wrong is
/// only what eight threads could do too; the extra threads compete with the
/// title's for the processors. They are made either way (with the switch
/// named in `VICTORY_AB` or set) and sleep while it is off.
fn more() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_THIN_MORE") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_MORE").is_some_and(|v| v != "0"))
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// When the title submitted it, in microseconds (0: not yet), and the
    /// microseconds its words took to translate so far ([`LATE`]).
    submitted_us: AtomicU64,
    busy_us: AtomicU64,
    /// When it last went among the recordings waiting for a thread (0:
    /// never), for [`QUEUED`].
    queued_us: AtomicU64,
    /// For [`LONGEST`]: calls translated, when its first words began to be
    /// translated (0: not yet), draws and dispatches translated, and the
    /// microseconds its threads waited for locks meanwhile
    /// ([`cost::waited`]).
    calls: AtomicU64,
    began_us: AtomicU64,
    work: AtomicU64,
    waited_us: AtomicU64,
}

/// Since the last line, of the recordings translated to their end: the one
/// that took longest to translate, and how many took over [`LONG_LIST_US`].
/// A recording is translated by one thread at a time, in order: such a list
/// is what the submitting thread waits for while the other threads have
/// nothing to do, and what it is made of says what would shorten it.
static LONGEST: Mutex<Longest> = Mutex::new(Longest { busy: 0, calls: 0, span: 0, work: 0, waited: 0, kind: 0 });
static LONG_LISTS: AtomicU64 = AtomicU64::new(0);
const LONG_LIST_US: u64 = 8_000;

/// What [`LONGEST`] keeps of a recording: microseconds translating, calls,
/// microseconds from its first words translated to its end, draws and
/// dispatches, microseconds waited for locks, and the kind of list (0
/// direct, 2 compute, 3 copy).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Longest {
    busy: u64,
    calls: u64,
    span: u64,
    work: u64,
    waited: u64,
    kind: u32,
}

/// Since the last line: submitted recordings that waited for a thread
/// (among [`READY`] after their submission), the microseconds they waited
/// in all, the most of one. Waits here are what more threads, or taking
/// submitted lists first, would take away; the rest of the lateness is
/// translation itself.
static QUEUED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The title needs the open back list for a synchronous host API call.
    waiting_for_back: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            submitted_us: AtomicU64::new(0),
            busy_us: AtomicU64::new(0),
            queued_us: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            began_us: AtomicU64::new(0),
            work: AtomicU64::new(0),
            waited_us: AtomicU64::new(0),
        }
    }

    /// A thread took it to translate: how long it stood waiting for one
    /// after it was submitted ([`QUEUED`]).
    fn picked(&self) {
        let submitted = self.submitted_us.load(Relaxed);
        if submitted == 0 {
            return;
        }
        let since = submitted.max(self.queued_us.load(Relaxed));
        let waited = crate::host::now_us().saturating_sub(since);
        QUEUED[0].fetch_add(1, Relaxed);
        QUEUED[1].fetch_add(waited, Relaxed);
        QUEUED[2].fetch_max(waited, Relaxed);
    }

    /// Translated to its end, after `busy` microseconds: noted for
    /// [`LONGEST`].
    fn finished(&self, busy: u64) {
        if busy > LONG_LIST_US {
            LONG_LISTS.fetch_add(1, Relaxed);
        }
        let span = crate::host::now_us().saturating_sub(self.began_us.load(Relaxed));
        let mut longest = held(&LONGEST);
        if busy > longest.busy {
            *longest = Longest {
                busy,
                calls: self.calls.load(Relaxed),
                span,
                work: self.work.load(Relaxed),
                waited: self.waited_us.load(Relaxed),
                kind: self.kind,
            };
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is.
    fn run(&self) {
        loop {
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    if inner.waiting_for_back {
                        self.moved.notify_all();
                    }
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let began = std::time::Instant::now();
            if self.began_us.load(Relaxed) == 0 {
                self.began_us.store(crate::host::now_us().max(1), Relaxed);
            }
            let waited = cost::waited();
            let timed = crate::critical::call_timer();
            let (calls, closed, work) = translate(back, &chunk, || self.abandoned.load(Acquire));
            drop(timed);
            let took = began.elapsed().as_micros() as u64;
            STATS[0].fetch_add(calls, Relaxed);
            STATS[1].fetch_add(took, Relaxed);
            self.calls.fetch_add(calls, Relaxed);
            self.work.fetch_add(work, Relaxed);
            self.waited_us.fetch_add(cost::waited().saturating_sub(waited), Relaxed);
            let busy = self.busy_us.fetch_add(took, Relaxed) + took;
            let mut inner = held(&self.inner);
            inner.kept.push(chunk);
            if closed {
                late(busy, self.submitted_us.load(Relaxed));
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                self.finished(busy);
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

/// The next recording to translate. A thread past [`THREADS`] (`extra`)
/// gives up waiting while [`more`] is off (`None`); one it was woken for it
/// takes all the same, so that no word to the threads is lost.
fn next(extra: bool) -> Option<Arc<Recording>> {
    let mut ready = held(&READY);
    loop {
        // Submitted ones first ([`URGENT`], under the same lock).
        if let Some(r) = held(&URGENT).pop_front() {
            return Some(r);
        }
        if let Some(r) = ready.pop_front() {
            return Some(r);
        }
        if extra && !more() {
            return None;
        }
        ready = if extra {
            // (Looks at the switch again now and then.)
            WORK.wait_timeout(ready, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0
        } else {
            WORK.wait(ready).unwrap_or_else(|e| e.into_inner())
        };
    }
}

/// How many threads are made: `asked` (`VICTORY_THIN_THREADS`, 1 to 32: all
/// of them always translate), else [`THREADS`], and up to
/// [`threads_with_more`] if [`more`] may be on in this run (`flips`: named
/// in `VICTORY_AB`; or set). The second: how many of them always translate.
fn thread_counts(asked: Option<usize>, processors: usize, flips: bool, set: bool) -> (usize, usize) {
    match asked {
        Some(n) => {
            let n = n.clamp(1, 32);
            (n, n)
        }
        None if flips || set => (threads_with_more(processors), THREADS),
        None => (THREADS, THREADS),
    }
}

fn start() {
    #[cfg(feature = "diagnostics")]
    let flips = crate::ab::bit("VICTORY_THIN_MORE").is_some();
    #[cfg(not(feature = "diagnostics"))]
    let flips = false;
    let (threads, always) = thread_counts(
        std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()),
        std::thread::available_parallelism().map_or(THREADS, |n| n.get()),
        flips,
        std::env::var_os("VICTORY_THIN_MORE").is_some_and(|v| v != "0"),
    );
    for i in 0..threads {
        let extra = i >= always;
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("victory-list");
            crate::queue::no_drain_here();
            cost::translate_here(true);
            let mut priority = crate::cores::Raised::beside();
            loop {
                let Some(recording) = next(extra) else {
                    // Off: asleep, looking at the switch now and then.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                };
                priority.keep();
                recording.picked();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(
        threads,
        always,
        "list calls are written down and translated by threads of ours (VICTORY_THIN=1; the threads past `always` only with VICTORY_THIN_MORE)"
    );
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            // (Before its last words go: they may be translated at once.)
            if let Some(r) = &front.recording {
                r.submitted_us.store(crate::host::now_us().max(1), Relaxed);
            }
            front.close();
            front.submitted = true;
            if let Some(r) = &front.recording
                && !r.done()
            {
                hurry(r);
            }
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3]
    );
    let [late_n, late_us, late_most, longest] = [0, 1, 2, 3].map(|i| LATE[i].swap(0, Relaxed));
    tracing::info!(
        "lists' translation behind the title's submits (VICTORY_THIN): {:.1} lists a frame still translated after their submit, \
         {:.2} ms after it on average, the latest {:.1} ms; the longest one list took to translate {:.1} ms (one thread at a time); \
         more threads (VICTORY_THIN_MORE) {}",
        late_n as f64 / frames,
        late_us as f64 / 1e3 / late_n.max(1) as f64,
        late_most as f64 / 1e3,
        longest as f64 / 1e3,
        if more() { "on" } else { "off" }
    );
    #[cfg(feature = "diagnostics")]
    costs_line(frames);
}

/// The translators' costs, per frame: what the longest list was made of,
/// how long submitted lists stood waiting for a thread, and what the
/// threads waited for and made besides translating ([`cost`]).
#[cfg(feature = "diagnostics")]
fn costs_line(frames: f64) {
    let queued = [0, 1, 2].map(|i| QUEUED[i].swap(0, Relaxed));
    let longest = std::mem::take(&mut *held(&LONGEST));
    let owned = crate::descriptor::host::OWNED_COUNTS.each_ref().map(|c| c.load(Relaxed));
    tracing::info!(
        "translators' costs (VICTORY_THIN): the longest list since the last line {:.1} ms translating ({} calls, {} of them draws and dispatches, \
         {:.1} ms waiting for locks, a {} list; {:.1} ms from its first words translated to its end), {:.2} lists over {} ms a frame; \
         submitted lists waiting for a thread {:.1} a frame, {:.1} ms in all, the longest {:.1} ms; moved ahead (VICTORY_THIN_URGENT) {:.1}; \
         lists hold what their tables show (VICTORY_LIST_HOLDS) {}; since the start, a recording's views taken up again {} of {} \
         (VICTORY_LIST_VIEWS_OWNED {}); on these threads (all of them, per frame): {}",
        longest.busy as f64 / 1000.0,
        longest.calls,
        longest.work,
        longest.waited as f64 / 1000.0,
        kind_name(longest.kind),
        longest.span as f64 / 1000.0,
        LONG_LISTS.swap(0, Relaxed) as f64 / frames,
        LONG_LIST_US / 1000,
        queued[0] as f64 / frames,
        queued[1] as f64 / 1000.0 / frames,
        queued[2] as f64 / 1000.0,
        HURRIED.swap(0, Relaxed) as f64 / frames,
        if crate::descriptor::host::list_holds() { "on" } else { "off" },
        owned[0],
        owned[0] + owned[1],
        if crate::descriptor::host::list_views_owned() { "on" } else { "off" },
        cost::line(frames)
    );
}

/// The kind of a list, as the costs' line names it.
#[cfg(feature = "diagnostics")]
fn kind_name(kind: u32) -> &'static str {
    match kind {
        0 => "direct",
        2 => "compute",
        3 => "copy",
        _ => "other",
    }
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Lets a host API record at the current position of the title's open list.
/// The caller is the sole writer of this list until its API call returns.
/// Only preceding chunks of this recording have to finish translation.
pub(crate) fn for_external(this: This) -> Option<This> {
    if this.is_null() {
        return None;
    }
    if super::host_list(this).is_some() {
        return Some(this);
    }
    let front = front(this);
    if front.closed {
        return None;
    }
    front.hand_over();
    let recording = front.recording.as_ref()?;
    let mut inner = held(&recording.inner);
    if inner.scheduled {
        inner.waiting_for_back = true;
        inner = recording.moved.wait_while(inner, |i| i.scheduled).unwrap_or_else(|e| e.into_inner());
        inner.waiting_for_back = false;
    }
    (inner.back != 0).then_some(inner.back as This)
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    SAMPLE_MASK sample_mask = state::sample_mask, (mask: u64);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    front(this).put(BARRIER_GROUPS, &[u64::from(count)]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Makes the calls of a stream on `list`: how many, whether the last one
/// closed it, and how many of them drew or dispatched ([`WORK_OPS`]). Once
/// `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool, u64) {
    let (mut i, mut calls, mut closed, mut work) = (0, 0, false, 0);
    let mut skip = left();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        work += u64::from(WORK_OPS.contains(&op));
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => super::barrier_groups(list, n as u32, std::ptr::null()),
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed, work)
}

/// The calls that draw or dispatch ([`translate`]'s count of them).
const WORK_OPS: [u64; 7] = [
    Plain::DRAW as u64,
    Plain::DRAW_INDEXED as u64,
    Plain::DISPATCH as u64,
    Plain::DISPATCH_X as u64,
    Plain::DISPATCH_MESH as u64,
    Plain::DISPATCH_MESH_X as u64,
    Plain::EXECUTE_INDIRECT as u64,
];

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = sample_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_threads_only_when_asked_and_with_the_processors() {
        // 16 logical processors (a 7800X3D): 10 made, 8 always at work.
        assert_eq!(thread_counts(None, 16, true, false), (10, 8));
        assert_eq!(thread_counts(None, 16, false, true), (10, 8));
        assert_eq!(thread_counts(None, 16, false, false), (8, 8));
        // 24: 16.
        assert_eq!(thread_counts(None, 24, true, false), (16, 8));
        // Few processors: no more than the eight.
        assert_eq!(thread_counts(None, 8, true, false), (8, 8));
        assert_eq!(thread_counts(None, 15, true, false), (10, 8));
        assert_eq!(thread_counts(None, 64, true, true), (16, 8));
        // Asked for: all of them, the switch or not.
        assert_eq!(thread_counts(Some(12), 24, true, true), (12, 12));
        assert_eq!(thread_counts(Some(0), 24, false, false), (1, 1));
        assert_eq!(thread_counts(Some(99), 24, false, false), (32, 32));
    }

    /// A recording translated after its submit is counted as late, with
    /// how long after; one not submitted only gives its translation time.
    #[test]
    fn lists_translated_after_their_submit_are_counted() {
        let before = LATE.each_ref().map(|l| l.load(Relaxed));
        late(7_000, 0);
        assert_eq!(LATE[0].load(Relaxed), before[0], "not submitted: not late");
        assert!(LATE[3].load(Relaxed) >= 7_000);
        let submitted = crate::host::now_us() + 1;
        std::thread::sleep(std::time::Duration::from_millis(4));
        late(10, submitted);
        assert_eq!(LATE[0].load(Relaxed), before[0] + 1);
        assert!(LATE[1].load(Relaxed) - before[1] >= 3_000);
        assert!(LATE[2].load(Relaxed) >= 3_000);
    }

    /// A submitted recording taken by a thread counts the time since its
    /// submit, or since it last went among the waiting ones if that is
    /// later; one not submitted counts nothing.
    #[test]
    fn submitted_lists_waiting_for_a_thread_are_counted() {
        let r = Recording::new(0);
        let before = QUEUED.each_ref().map(|q| q.load(Relaxed));
        r.picked();
        assert_eq!(QUEUED[0].load(Relaxed), before[0], "not submitted");
        let now = crate::host::now_us().max(1);
        r.submitted_us.store(now, Relaxed);
        // Queued again 10 ms after the submit: the wait is from there.
        r.queued_us.store(now + 10_000, Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(15));
        r.picked();
        assert_eq!(QUEUED[0].load(Relaxed), before[0] + 1);
        let waited = QUEUED[1].load(Relaxed) - before[1];
        assert!(waited < 10_000, "from the later of the two: {waited}");
        r.queued_us.store(0, Relaxed);
        r.picked();
        assert!(QUEUED[1].load(Relaxed) - before[1] - waited >= 15_000);
    }

    /// The longest list is kept with what it was made of; a shorter one
    /// after it does not take its place, and the line takes it away.
    #[test]
    fn the_longest_list_is_named_with_its_calls_and_waits() {
        // (Far longer than any other test's.)
        let long = Recording::new(2);
        long.calls.store(900, Relaxed);
        long.work.store(300, Relaxed);
        long.waited_us.store(4_000, Relaxed);
        long.began_us.store(crate::host::now_us().max(1), Relaxed);
        let lists = LONG_LISTS.load(Relaxed);
        long.finished(u64::MAX / 2);
        assert!(LONG_LISTS.load(Relaxed) > lists);
        let short = Recording::new(0);
        short.calls.store(5, Relaxed);
        short.finished(u64::MAX / 4);
        let kept = *held(&LONGEST);
        assert_eq!(
            (kept.busy, kept.calls, kept.work, kept.waited, kept.kind),
            (u64::MAX / 2, 900, 300, 4_000, 2)
        );
        assert_eq!(std::mem::take(&mut *held(&LONGEST)), kept);
        assert_eq!(*held(&LONGEST), Longest::default());
    }

    /// Draws and dispatches are counted among the calls of a stream.
    #[test]
    fn draws_and_dispatches_are_counted() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        f.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, 0, 0]);
        let s = std::mem::take(&mut f.words);
        // (Left: nothing is made, the calls are only counted.)
        let (calls, closed, work) = translate(std::ptr::null(), &s, || true);
        assert_eq!((calls, closed, work), (3, false, 0), "skipped calls are no work");
        assert!(WORK_OPS.contains(&(Plain::EXECUTE_INDIRECT as u64)));
        assert!(!WORK_OPS.contains(&(Plain::DRAW as u64 + 100)));
    }

    /// A submitted list moves from the waiting ones to the urgent ones, in
    /// the order of the submits; one not waiting is not moved.
    #[test]
    fn a_submitted_list_moves_ahead() {
        let [a, b, c] = [0, 1, 2].map(|_| Arc::new(Recording::new(0)));
        let mut ready: VecDeque<_> = [a.clone(), b.clone(), c.clone()].into();
        let mut urgent = VecDeque::new();
        assert!(move_ahead(&mut ready, &mut urgent, &c));
        assert!(move_ahead(&mut ready, &mut urgent, &a));
        assert!(!move_ahead(&mut ready, &mut urgent, &a), "not waiting any more");
        assert!(ready.len() == 1 && Arc::ptr_eq(&ready[0], &b));
        assert!(Arc::ptr_eq(&urgent[0], &c) && Arc::ptr_eq(&urgent[1], &a));
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }
}
