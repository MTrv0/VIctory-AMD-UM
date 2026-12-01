//! The send stage (`VICTORY_SEND_STAGE=1`; off by default; does nothing
//! unless submissions are sent ahead, [`super::late`]): the end of each
//! submission sent ahead goes to a thread of its own ("victory-send"),
//! strictly in the order the submissions were prepared.
//!
//! Why: the thread that prepares submissions is the frame's bound here. The
//! last part of each submission, the wait for its round of the heaps'
//! records (`crate::descriptor::SyncedHeaps`), the slots that waited for a
//! texture's host copy, `ExecuteCommandLists` per part and the fence's
//! signal, and the landed lists' reset, does not need the submission lock:
//! here it runs beside the preparing of the next submission.
//!
//! What stays with the preparing thread, in order, and why the order of the
//! queue and the fence's meaning are those of the inline way:
//!
//! - The submission's fence value is given there (`*submitted += 1`) and its
//!   flight joins the line there, before the next submission is looked at:
//!   that one's checks (`late_blocked`, the steps on the card, the stale
//!   look) see what this one declared. The threads that wait for a value
//!   (the relay, the helper, a settle) wait with `SetEventOnCompletion`,
//!   which is right for a value not signalled yet; every value given is
//!   handed here and signalled, in the order given (one thread, a queue in
//!   order; a job is never dropped, and a failed signal ends the run).
//! - Everything else that goes to the drawing queue first waits until what
//!   was handed is on it ([`drain`]): a settle (and so every submission
//!   waited for, a present not sent ahead, the sweep, a resize), the sends to
//!   copies in the card's memory (`Host::card_before`, so `QUEUE_ORDER` keeps
//!   its meaning: what it numbers goes to the queue under it, behind every
//!   earlier submission), a present sent ahead (`Host::execute_own` returns
//!   only once its copy is on the queue, so DXGI's Present follows every
//!   earlier `ExecuteCommandLists`), a submission waited for.
//! - A step of the next submission that writes a heap's title memory first
//!   waits for the round of the heaps' records handed here
//!   ([`before_heap_write`]): that round must not see records written for a
//!   later submission, as inline it had ended before the next was prepared.
//! - The relay's fetch on the drawing queue says which flights it ran behind
//!   by the last value really signalled ([`sent_fence`]), not by the line.
//!
//! Left as it was: the tiles given to a texture's levels at a step
//! (`crate::tiles`, `UpdateTileMappings` on the same queue) may now go to the
//! queue ahead of an earlier submission handed here. They only give memory
//! to levels that had none, and no view made before shows a level without
//! tiles ([`crate::tiles`]' rules), so an earlier list reads what it read.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;

/// Whether the send stage is on: `VICTORY_SEND_STAGE=1`, submissions are
/// sent ahead ([`super::late`]) and its thread could be started. Read once
/// (a submission handed must be sent by the same way: no `VICTORY_AB`).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var_os("VICTORY_SEND_STAGE").is_some_and(|v| v == "1") {
            return false;
        }
        if !super::late() {
            tracing::info!("VICTORY_SEND_STAGE=1 does nothing: submissions are not sent ahead (VICTORY_LATE_WAIT, VICTORY_RELAY)");
            return false;
        }
        match std::thread::Builder::new().name("victory-send".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    "the end of each submission (the wait for the heaps' records, the lists sent, the landed lists reset) is done by a \
                     thread of its own (VICTORY_SEND_STAGE=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread for the send stage: submissions are sent by the preparing thread (VICTORY_SEND_STAGE=1)");
                false
            }
        }
    })
}

/// What is left of a submission once it is prepared.
pub(super) struct Job {
    /// The round of the heaps' records the lists need; waited for first.
    pub(super) heaps: crate::descriptor::SyncedHeaps,
    /// `crate::port_journal::on()` when it was begun.
    pub(super) heaps_on: bool,
    /// The textures made since the last submission, whose waiting slots are
    /// made before the lists run (`crate::descriptor::take_made_late`).
    pub(super) made: Vec<usize>,
    pub(super) lists: Vec<Option<ID3D12CommandList>>,
    /// Where a part begins in `lists`: each goes in a call of its own.
    pub(super) cuts: Vec<usize>,
    /// The value signalled on the host's fence behind them.
    pub(super) value: u64,
    /// For the timeline.
    #[cfg(feature = "diagnostics")]
    pub(super) stamp: Option<usize>,
}

// SAFETY: D3D12 lists (free-threaded), closed, which nothing records into
// until their submission has run; the rest is plain data.
unsafe impl Send for Job {}

/// Jobs in the order handed, and how many were handed and done: the order
/// and the waits of the stage, apart from what a job is.
pub(super) struct Line<J> {
    state: Mutex<(VecDeque<J>, u64, u64)>,
    /// Told when a job is handed.
    more: Condvar,
    /// Told when a job is done.
    done: Condvar,
}

impl<J> Line<J> {
    pub(super) const fn new() -> Line<J> {
        Line {
            state: Mutex::new((VecDeque::new(), 0, 0)),
            more: Condvar::new(),
            done: Condvar::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, (VecDeque<J>, u64, u64)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Puts `job` at the end.
    pub(super) fn hand(&self, job: J) {
        let mut s = self.state();
        s.0.push_back(job);
        s.1 += 1;
        drop(s);
        self.more.notify_one();
    }

    /// The first job not taken yet, when there is one.
    pub(super) fn next(&self) -> J {
        let mut s = self.state();
        loop {
            if let Some(job) = s.0.pop_front() {
                return job;
            }
            s = self.more.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The job taken last is done.
    pub(super) fn finished(&self) {
        self.state().2 += 1;
        self.done.notify_all();
    }

    /// Until every job handed before this call is done; whether it waited.
    pub(super) fn drain(&self) -> bool {
        let mut s = self.state();
        let target = s.1;
        if s.2 >= target {
            return false;
        }
        while s.2 < target {
            s = self.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        true
    }
}

static LINE: Line<Job> = Line::new();

/// The last value signalled on the host's fence by the stage's thread (on
/// the queue: everything before it is too).
static SENT_FENCE: AtomicU64 = AtomicU64::new(0);

/// The round of the heaps' records of the last job handed (0: none).
static HANDED_ROUND: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SENDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Since the last frame line: jobs; nanoseconds of the stage's thread
/// waiting for the heaps' records, making waiting slots, sending, resetting
/// landed lists; the preparing threads' waits for the jobs before ([`drain`])
/// and their nanoseconds; their waits for the round handed before a step
/// writes a heap's memory ([`before_heap_write`]) and their nanoseconds.
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// Hands the end of a submission to the thread; called under the
/// submission lock, so jobs come in the order of their fence values.
pub(super) fn hand(job: Job) {
    if let Some(round) = job.heaps.round() {
        HANDED_ROUND.fetch_max(round, Ordering::AcqRel);
    }
    LINE.hand(job);
}

/// Waits until every job handed so far is on the queue. Nothing if the
/// stage is off, or on its own thread.
pub(super) fn drain() {
    if !on() || SENDER.get() {
        return;
    }
    let began = std::time::Instant::now();
    let waiting = crate::timeline::span("waiting for the send stage");
    if LINE.drain() {
        STATS[5].fetch_add(1, Ordering::Relaxed);
        STATS[6].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    waiting.end();
}

/// A step of the submission being prepared is about to write title memory
/// of a heap of descriptors (or may): the round handed with the submission
/// before it reads the title's records, and must not see these.
pub(super) fn before_heap_write() {
    if !on() {
        return;
    }
    let round = HANDED_ROUND.load(Ordering::Acquire);
    let began = std::time::Instant::now();
    if crate::descriptor::wait_round(round) {
        STATS[7].fetch_add(1, Ordering::Relaxed);
        STATS[8].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// The last value of the host's fence known to be on the drawing queue.
pub(super) fn sent_fence() -> u64 {
    SENT_FENCE.load(Ordering::Acquire)
}

fn worker() {
    crate::cores::keep_on_fast_cores("victory-send");
    SENDER.set(true);
    let Some(host) = super::host() else {
        return;
    };
    let mut priority = crate::cores::Raised::beside();
    loop {
        let job = LINE.next();
        priority.keep();
        let value = job.value;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| send(host, job))).is_err() {
            super::fail(format_args!("the send stage panicked sending the submission of fence value {value} (VICTORY_SEND_STAGE=1)"));
        }
        LINE.finished();
        let landing = std::time::Instant::now();
        let _landing = crate::timeline::span("send stage: landed lists reset and given back");
        super::land();
        STATS[4].fetch_add(landing.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

fn send(host: &super::Host, job: Job) {
    let Job {
        heaps,
        heaps_on,
        made,
        lists,
        cuts,
        value,
        #[cfg(feature = "diagnostics")]
        stamp,
    } = job;
    STATS[0].fetch_add(1, Ordering::Relaxed);
    let mut stage = crate::timeline::span("send stage: waiting for the heaps' records");
    let began = std::time::Instant::now();
    drop(heaps);
    let waited = began.elapsed().as_nanos() as u64;
    crate::port_journal::heaps_waited(waited, heaps_on);
    STATS[1].fetch_add(waited, Ordering::Relaxed);
    stage.next("send stage: slots that waited for a texture");
    let making = std::time::Instant::now();
    crate::descriptor::make_waiting_of(made);
    STATS[2].fetch_add(making.elapsed().as_nanos() as u64, Ordering::Relaxed);
    stage.next("send stage: sending");
    let sending_began = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    let sending = crate::timeline::ticks();
    // SAFETY: closed lists; the fence is ours, and its values are given in
    // the order the jobs come.
    let signalled = unsafe {
        let mut from = 0;
        for to in cuts.into_iter().chain([lists.len()]) {
            host.queue.ExecuteCommandLists(&lists[from..to]);
            from = to;
        }
        host.queue.Signal(&host.fence, value)
    };
    if let Err(e) = signalled {
        super::fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
    }
    SENT_FENCE.store(value, Ordering::Release);
    super::awake::sent(&host.device);
    #[cfg(feature = "diagnostics")]
    crate::timeline::sent(sending, value, stamp);
    host.card_sent();
    STATS[3].fetch_add(sending_began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    stage.end();
}

/// For the split of the preparing on the frame line: empty when the stage
/// is off (the line stays as it was).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) fn split_text(frames: f64) -> String {
    if !on() {
        return String::new();
    }
    let s: Vec<f64> = STATS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1e6 / frames;
    format!(
        "; the send stage (VICTORY_SEND_STAGE=1), a thread of its own: {:.1} submissions, {:.1} ms waiting for the heaps' records, \
         {:.1} making slots that waited for a texture, {:.1} sending the lists, {:.1} resetting landed lists; the submitting thread \
         waited for it {:.1} times ({:.1} ms), and for its round of the heaps' records before a step wrote a heap {:.1} times ({:.1} ms)",
        s[0] / frames,
        ms(1),
        ms(2),
        ms(3),
        ms(4),
        s[5] / frames,
        ms(6),
        s[7] / frames,
        ms(8),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stage's line: jobs come out in the order handed, and a drain
    /// returns only once every job handed before it is done, wherever the
    /// thread that takes them is meanwhile.
    #[test]
    fn jobs_go_in_order_and_a_drain_waits_for_those_before_it() {
        static ORDER: Line<u64> = Line::new();
        static DONE_UP_TO: AtomicU64 = AtomicU64::new(0);
        const JOBS: u64 = 20_000;
        let taker = std::thread::spawn(|| {
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            for want in 1..=JOBS {
                let job = ORDER.next();
                assert_eq!(job, want, "out of order");
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                if seed % 64 == 0 {
                    std::thread::yield_now();
                }
                DONE_UP_TO.store(job, Ordering::Release);
                ORDER.finished();
            }
        });
        for job in 1..=JOBS {
            ORDER.hand(job);
            if job % 97 == 0 || job % 1000 == 999 {
                ORDER.drain();
                assert!(DONE_UP_TO.load(Ordering::Acquire) >= job, "a drain came back before job {job} was done");
            }
        }
        ORDER.drain();
        assert_eq!(DONE_UP_TO.load(Ordering::Acquire), JOBS);
        taker.join().unwrap();
        // (Nothing handed since: a drain does not wait.)
        assert!(!ORDER.drain());
    }

    /// A round of 0 or one done is not waited for; nothing to wait for says
    /// so.
    #[test]
    fn rounds_done_are_not_waited_for() {
        assert!(!crate::descriptor::wait_round(0));
        assert_eq!(crate::descriptor::SyncedHeaps::none().round(), None);
    }

    /// Off unless asked for.
    #[test]
    fn the_stage_is_off_unless_asked_for() {
        if std::env::var_os("VICTORY_SEND_STAGE").is_some() {
            return;
        }
        assert!(!on());
    }

    /// With the stage on: submissions sent ahead, each a copy of its number
    /// into the same bytes, go to the card in order and behind the values
    /// given: after a drain the last value signalled is the last given, and
    /// once all have run the bytes hold the last number.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_SEND_STAGE=1 and a process of its own"]
    fn submissions_handed_to_the_stage_run_in_order() {
        let Some(host) = super::super::host() else {
            return;
        };
        assert!(on(), "set VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_SEND_STAGE=1");
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        let mut lists = Vec::new();
        for round in 1..=64u8 {
            let list = host.new_list().unwrap();
            let (upload, data) = host.upload_buffer(256).unwrap();
            // SAFETY: the mapping of 256 bytes; an open list and live buffers.
            unsafe {
                std::ptr::write_bytes(data, round, 256);
                list.list.CopyBufferRegion(&out, 0, &upload, 0, 256);
                list.list.ResourceBarrier(&[super::super::transition(
                    &out,
                    windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST,
                    windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            list.keep(&upload);
            list.close();
            host.execute_own(&list);
            // A present's copy is on the queue when this returns.
            assert_eq!(sent_fence(), super::super::line().target, "round {round}: not on the queue at once");
            lists.push(list);
        }
        super::super::settle_now(super::super::WHY_SYNC);
        // SAFETY: the mapping; every copy into it has run.
        let read = unsafe { std::slice::from_raw_parts(out_data, 256) };
        assert!(read.iter().all(|&b| b == 64), "the last submission's bytes");
    }
}
