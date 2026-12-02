//! Diagnostics: what the long frames have that the others do not
//! (`VICTORY_FRAME_SERIES=1`, off unless set). The lines of every five
//! seconds are means over some hundred frames: they say what a frame costs,
//! not why one in a few takes half as long again. Here the counters those
//! lines are made of are read at every present, so that each frame has its
//! own share of them, and every some hundred frames ([`window`]) one line says
//!
//! - how the long frames lie among the others (after how many frames the
//!   next one comes: a 1 for most is frames long and short in turn, one
//!   figure for most a period, a spread chance);
//! - which counters are higher in the long frames, in the frame before one
//!   and in the frame after it, than in the rest;
//! - the times themselves.
//!
//! A counter is read as it stands (they are summed up for the log alone);
//! the thread that writes the five-second lines takes them back to nothing,
//! and the frame that happens in is left out of the comparison.

use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

use crate::copystat::C;

/// Frames a line is made of (`VICTORY_FRAME_SERIES=<frames>` from 30 on; 1:
/// 240).
fn window() -> usize {
    static WINDOW: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WINDOW.get_or_init(|| {
        let asked = std::env::var("VICTORY_FRAME_SERIES").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
        if asked >= 30 { asked.min(2000) } else { 240 }
    })
}

/// Whether it is on (`VICTORY_FRAME_SERIES=1`, or the frames of a line).
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| read_switch(std::env::var("VICTORY_FRAME_SERIES").ok().as_deref()))
}

/// `1`, or the frames of a line from 30 on.
fn read_switch(value: Option<&str>) -> bool {
    value.and_then(|v| v.trim().parse::<usize>().ok()).is_some_and(|n| n == 1 || n >= 30)
}

/// The title's own moments, each kept as the times between one and the next
/// (ms) since the last line: its frames' beginnings (the frame wait that
/// hands out a token) and its present calls. Ours are the presents shown. If
/// the title's come evenly and ours do not, the unevenness is made between
/// its call and our showing; if its own come in turns too, it waits on us.
pub(crate) const TITLE_FRAME: usize = 0;
pub(crate) const TITLE_PRESENT: usize = 1;

struct Marks {
    last: Option<std::time::Instant>,
    ms: Vec<f32>,
}

static MARKS: [Mutex<Marks>; 2] = [const { Mutex::new(Marks { last: None, ms: Vec::new() }) }; 2];

/// One of the title's moments happened now.
pub(crate) fn mark(which: usize) {
    if !on() {
        return;
    }
    let now = std::time::Instant::now();
    let mut m = MARKS[which].lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = m.last.replace(now) {
        if m.ms.len() < 4096 {
            m.ms.push((now - last).as_secs_f32() * 1000.0);
        }
    }
}

/// What a line says of one kind of the title's moments, taking them.
fn marks_text(which: usize, what: &str) -> String {
    use std::fmt::Write;
    let ms = std::mem::take(&mut MARKS[which].lock().unwrap_or_else(|e| e.into_inner()).ms);
    if ms.len() < 4 {
        return String::new();
    }
    let (median, edge, long) = long(&ms);
    let g = gaps(&long);
    let mut text = format!(
        "; {what}: {} of them, median {median:.1} ms, {} long (over {edge:.1}), the next long one after 1: {}, 2: {}, 3: {}, more: {}; \
         one's time with the next one's {:+.2}; the times: ",
        ms.len(),
        long.iter().filter(|l| **l).count(),
        g[0],
        g[1],
        g[2],
        g[3] + g[4] + g[5],
        with_next(&ms)
    );
    for t in &ms {
        let _ = write!(text, "{t:.0} ");
    }
    text
}

/// What a counter counts: its figure is divided by this for the line, and
/// the line says the unit.
#[derive(Clone, Copy, PartialEq)]
enum Unit {
    /// Nanoseconds, shown as milliseconds.
    Ns,
    /// Microseconds, shown as milliseconds.
    Us,
    /// Bytes, shown as megabytes.
    Bytes,
    /// A count.
    N,
}

impl Unit {
    fn scale(self) -> f64 {
        match self {
            Unit::Ns => 1e6,
            Unit::Us => 1e3,
            Unit::Bytes => (1 << 20) as f64,
            Unit::N => 1.0,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Unit::Ns | Unit::Us => "ms",
            Unit::Bytes => "MB",
            Unit::N => "",
        }
    }
}

/// The counters read, as they stand now, in the order of [`NAMES`].
fn read(out: &mut Vec<u64>) {
    out.clear();
    out.extend(super::SPLIT.iter().map(|n| n.load(Relaxed)));
    out.extend(super::CARD_CLOCK_US.iter().map(|n| n.load(Relaxed)));
    out.extend(super::RELAY_STATS.iter().take(5).map(|n| n.load(Relaxed)));
    out.extend(super::PREPARING.iter().map(|n| n.load(Relaxed)));
    out.extend(super::COPY_BACK.iter().map(|n| n.load(Relaxed)));
    out.extend(super::SUBMISSION_US.iter().map(|n| n.load(Relaxed)));
    out.extend(crate::queue::behind_series());
    out.extend(crate::draw::HEAP_SPLIT.iter().map(|n| n.load(Relaxed)));
    out.push(crate::draw::drawn());
    for c in COUNTED {
        out.push(crate::copystat::peek(c.0));
    }
}

/// Of `copystat`'s counters, those read.
const COUNTED: [(C, &str, Unit); 16] = [
    (C::Submissions, "submissions", Unit::N),
    (C::Refreshes, "refreshes", Unit::N),
    (C::RefreshBytes, "refreshed", Unit::Bytes),
    (C::CopyBytes, "copied", Unit::Bytes),
    (C::Watches, "write-watch askings", Unit::N),
    (C::WatchUs, "write-watch askings' time", Unit::Us),
    (C::GuardFaults, "guard faults", Unit::N),
    (C::GuardUs, "guards' time, all threads", Unit::Us),
    (C::TexHashed, "texture bytes hashed", Unit::Bytes),
    (C::TexChanged, "texture bytes detiled after a hash change", Unit::Bytes),
    (C::PipelineWaitUs, "waits for pipelines", Unit::Us),
    (C::SnapshotUs, "snapshots' time", Unit::Us),
    (C::PaceUs, "the title's frame waits asleep", Unit::Us),
    (C::UntilSubmitUs, "present to the first submission", Unit::Us),
    (C::TailUs, "last submission to the present call", Unit::Us),
    (C::WholeUs, "whole-range work", Unit::Us),
];

/// The names of what [`read`] reads before [`COUNTED`], and their units.
const NAMES: [(&str, Unit); 50] = [
    ("submit: asking the write watch", Unit::Ns),
    ("submit: title bytes under flights' writes", Unit::Ns),
    ("submit: the lists' steps", Unit::Ns),
    ("submit: snapshots", Unit::Ns),
    ("submit: copies in the card's memory", Unit::Ns),
    ("submit: sending the lists", Unit::Ns),
    ("submit: refreshes (of the steps)", Unit::Ns),
    ("submit: copies and fills (of the steps)", Unit::Ns),
    ("submit: finding what to ask", Unit::Ns),
    ("submit: refreshes one at a time", Unit::Ns),
    ("submit: refreshes one at a time, how many", Unit::N),
    ("submit: waiting for the submission lock", Unit::Ns),
    ("submit: planning steps on the card", Unit::Ns),
    ("submit: waiting for flights", Unit::Ns),
    ("submit: the heaps' records and what is swept", Unit::Ns),
    ("submit: at the end, waiting for the heaps' records", Unit::Ns),
    ("card: nothing of ours queued", Unit::Us),
    ("card: idle while the submitting thread worked", Unit::Us),
    ("card: the submitting thread stood waiting for it", Unit::Us),
    ("relay: landings", Unit::N),
    ("relay: flights landed", Unit::N),
    ("relay: waited for the card", Unit::Us),
    ("relay: waited for fetches", Unit::Us),
    ("relay: landing", Unit::Us),
    ("title memory copies' time", Unit::Us),
    ("title memory copied", Unit::Bytes),
    ("texture refreshes' time", Unit::Us),
    ("texture bytes hashed or uploaded", Unit::Bytes),
    ("copying back, time", Unit::Us),
    ("copied back", Unit::Bytes),
    ("preparing submissions", Unit::Us),
    ("waiting for the card in submissions", Unit::Us),
    ("line: submissions prepared", Unit::N),
    ("line: presents", Unit::N),
    ("line: depth when added", Unit::N),
    ("line: deepest", Unit::N),
    ("title threads waited for room in the line", Unit::Us),
    ("title threads waited at presents", Unit::Us),
    ("title threads waited in drains", Unit::Us),
    ("line: drains", Unit::N),
    ("the submitting thread worked", Unit::Us),
    ("line: waits not met at a present", Unit::N),
    ("line: submissions joined", Unit::N),
    ("the submitting thread worked in presents", Unit::Us),
    ("the submitting thread worked in signals and waits", Unit::Us),
    ("the submitting thread stood: nothing in the line", Unit::Us),
    ("the submitting thread stood: lists not translated", Unit::Us),
    ("the submitting thread stood: fences and values", Unit::Us),
    ("heap pass: slots", Unit::Ns),
    ("heap pass: spans and refreshes", Unit::Ns),
];
/// After [`NAMES`]: the heap pass's texture side and the draws.
const TAIL: [(&str, Unit); 2] = [("heap pass: textures", Unit::Ns), ("draws", Unit::N)];

fn name(i: usize) -> (&'static str, Unit) {
    if i < NAMES.len() {
        NAMES[i]
    } else if i < NAMES.len() + TAIL.len() {
        TAIL[i - NAMES.len()]
    } else {
        let c = &COUNTED[i - NAMES.len() - TAIL.len()];
        (c.1, c.2)
    }
}

/// A frame: its time (ms), its share of each counter, and whether a counter
/// went back to nothing in it.
struct Frame {
    ms: f32,
    share: Vec<f32>,
    reset: bool,
}

#[derive(Default)]
struct Series {
    before: Vec<u64>,
    now: Vec<u64>,
    frames: Vec<Frame>,
}

static SERIES: Mutex<Option<Series>> = Mutex::new(None);

/// A frame was presented, `ms` after the one before it.
pub(super) fn presented(ms: f32) {
    if !on() {
        return;
    }
    let mut guard = SERIES.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(Series::default);
    read(&mut s.now);
    if s.before.len() == s.now.len() {
        let mut reset = false;
        let share = s
            .now
            .iter()
            .zip(&s.before)
            .map(|(&now, &before)| {
                if now < before {
                    reset = true;
                    now as f32
                } else {
                    (now - before) as f32
                }
            })
            .collect();
        s.frames.push(Frame { ms, share, reset });
    }
    std::mem::swap(&mut s.before, &mut s.now);
    if s.frames.len() >= window() {
        let frames = std::mem::take(&mut s.frames);
        drop(guard);
        // (Not by the presenting thread: sorting and a long text.)
        let ahead = crate::queue::behind_frames_most();
        std::thread::spawn(move || {
            tracing::info!(
                "{}; VICTORY_SUBMIT_FRAMES is {ahead} now{}{}",
                line(&frames),
                marks_text(TITLE_FRAME, "the title's frames' beginnings"),
                marks_text(TITLE_PRESENT, "the title's present calls")
            )
        });
    }
}

/// The median of `ms`, the edge over which a frame is long, and which are:
/// over a quarter more than the frame a quarter of the way up and 5 ms more
/// (not the median: with long and short in turn the median is a long one).
fn long(ms: &[f32]) -> (f32, f32, Vec<bool>) {
    let mut sorted = ms.to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let short = sorted[sorted.len() / 4];
    let edge = (short * 1.25).max(short + 5.0);
    (median, edge, ms.iter().map(|&t| t > edge).collect())
}

/// After how many frames the next long one came: 1, 2, 3, 4, 5 to 8, 9 and
/// more.
fn gaps(long: &[bool]) -> [u32; 6] {
    let mut out = [0; 6];
    let mut last = None;
    for (i, _) in long.iter().enumerate().filter(|(_, l)| **l) {
        if let Some(l) = last {
            let band = match i - l {
                1 => 0,
                2 => 1,
                3 => 2,
                4 => 3,
                5..=8 => 4,
                _ => 5,
            };
            out[band] += 1;
        }
        last = Some(i);
    }
    out
}

/// How a frame's time goes with the next one's (-1 to 1): near -1, long and
/// short in turn; near 1, runs of long ones; near 0, neither.
fn with_next(ms: &[f32]) -> f32 {
    let n = ms.len();
    if n < 3 {
        return 0.0;
    }
    let mean = ms.iter().sum::<f32>() / n as f32;
    let var: f32 = ms.iter().map(|t| (t - mean) * (t - mean)).sum();
    if var <= 0.0 {
        return 0.0;
    }
    ms.windows(2).map(|w| (w[0] - mean) * (w[1] - mean)).sum::<f32>() / var
}

/// The line of a window.
fn line(frames: &[Frame]) -> String {
    use std::fmt::Write;
    let ms: Vec<f32> = frames.iter().map(|f| f.ms).collect();
    let (median, edge, long) = long(&ms);
    let n_long = long.iter().filter(|l| **l).count();
    let g = gaps(&long);
    let mut text = format!(
        "frame series (VICTORY_FRAME_SERIES): {} frames, median {median:.1} ms, {n_long} long (over {:.1}); the next long one came \
         after 1 frame {} times, 2: {}, 3: {}, 4: {}, 5-8: {}, 9 or more: {}; a frame's time with the next one's {:+.2} (-1: long \
         and short in turn, +1: in runs)",
        frames.len(),
        edge,
        g[0],
        g[1],
        g[2],
        g[3],
        g[4],
        g[5],
        with_next(&ms)
    );
    // The classes: the long frames, the frame before one, the frame after
    // one, the rest; a frame a counter went back in is in none.
    // (Where long frames come so often that few frames are neither long nor
    // next to one, "the rest" is every frame that is not long.)
    let near = |i: usize| long.get(i + 1).copied().unwrap_or(false) || i > 0 && long[i - 1];
    let apart = (0..frames.len()).filter(|&i| !frames[i].reset && !long[i] && !near(i)).count();
    let fold = apart < 8;
    let class = |i: usize| -> Option<usize> {
        if frames[i].reset {
            None
        } else if long[i] {
            Some(1)
        } else if fold {
            Some(0)
        } else if long.get(i + 1).copied().unwrap_or(false) {
            Some(2)
        } else if i > 0 && long[i - 1] {
            Some(3)
        } else {
            Some(0)
        }
    };
    let counters = frames.first().map_or(0, |f| f.share.len());
    let mut sums = vec![[0f64; 4]; counters];
    let mut count = [0f64; 4];
    let mut time = [0f64; 4];
    for (i, f) in frames.iter().enumerate() {
        let Some(c) = class(i) else { continue };
        count[c] += 1.0;
        time[c] += f64::from(f.ms);
        for (k, &v) in f.share.iter().enumerate() {
            sums[k][c] += f64::from(v);
        }
    }
    let mean = |k: usize, c: usize| if count[c] > 0.0 { sums[k][c] / count[c] / name(k).1.scale() } else { 0.0 };
    let _ = write!(
        text,
        "; frames' own time, ms: the rest {:.1} ({:.0} frames), long {:.1} ({:.0}), before a long one {:.1} ({:.0}), after one {:.1} ({:.0})",
        time[0] / count[0].max(1.0),
        count[0],
        time[1] / count[1].max(1.0),
        count[1],
        time[2] / count[2].max(1.0),
        count[2],
        time[3] / count[3].max(1.0),
        count[3]
    );
    if count[0] > 0.0 && count[1] > 0.0 {
        // What differs most: times by their difference in ms, the others
        // by how many times over.
        let mut times: Vec<(f64, usize)> = (0..counters)
            .filter(|&k| matches!(name(k).1, Unit::Ns | Unit::Us))
            .map(|k| {
                let most = (1..4).map(|c| (mean(k, c) - mean(k, 0)).abs()).fold(0.0, f64::max);
                (most, k)
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        text.push_str("; what differs, the rest / long / before / after: ");
        for &(_, k) in times.iter().take(16) {
            let (what, unit) = name(k);
            let _ = write!(text, "[{what} {:.2} / {:.2} / {:.2} / {:.2} {}] ", mean(k, 0), mean(k, 1), mean(k, 2), mean(k, 3), unit.word());
        }
        let mut others: Vec<(f64, usize)> = (0..counters)
            .filter(|&k| matches!(name(k).1, Unit::Bytes | Unit::N))
            .map(|k| {
                let rest = mean(k, 0).max(1e-3);
                let most = (1..4).map(|c| (mean(k, c) / rest).max(rest / mean(k, c).max(1e-3))).fold(0.0, f64::max);
                (most, k)
            })
            .collect();
        others.sort_by(|a, b| b.0.total_cmp(&a.0));
        for &(_, k) in others.iter().take(10) {
            let (what, unit) = name(k);
            let _ = write!(text, "[{what} {:.1} / {:.1} / {:.1} / {:.1} {}] ", mean(k, 0), mean(k, 1), mean(k, 2), mean(k, 3), unit.word());
        }
    }
    text.push_str("; the times: ");
    for t in &ms {
        let _ = write!(text, "{t:.0} ");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_counter_read_has_a_name() {
        let mut read_now = Vec::new();
        read(&mut read_now);
        assert_eq!(read_now.len(), NAMES.len() + TAIL.len() + COUNTED.len());
        assert_eq!(name(NAMES.len() + TAIL.len() - 1).0, "draws");
        assert_eq!(name(NAMES.len() + TAIL.len()).0, "submissions");
    }

    #[test]
    fn the_switch_is_one_or_the_frames_of_a_line() {
        assert!(read_switch(Some("1")));
        assert!(read_switch(Some(" 120 ")));
        assert!(!read_switch(Some("0")));
        assert!(!read_switch(Some("12")));
        assert!(!read_switch(Some("on")));
        assert!(!read_switch(None));
    }

    #[test]
    fn long_frames_are_those_well_over_the_median() {
        let ms = [40.0, 41.0, 60.0, 40.0, 39.0, 61.0, 40.0, 44.0];
        let (median, edge, long) = long(&ms);
        assert_eq!((median, edge), (41.0, 50.0));
        assert_eq!(long, [false, false, true, false, false, true, false, false]);
        assert_eq!(gaps(&long), [0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn turns_and_runs_are_told_apart() {
        let turns: Vec<f32> = (0..40).map(|i| if i % 2 == 0 { 40.0 } else { 60.0 }).collect();
        assert!(with_next(&turns) < -0.9);
        let runs: Vec<f32> = (0..40).map(|i| if i / 10 % 2 == 0 { 40.0 } else { 60.0 }).collect();
        assert!(with_next(&runs) > 0.7);
        let (_, _, long) = long(&turns);
        assert_eq!(gaps(&long)[1], 19);
    }

    #[test]
    fn a_line_names_what_the_long_frames_have() {
        let counters = NAMES.len() + TAIL.len() + COUNTED.len();
        let frames: Vec<Frame> = (0..60)
            .map(|i| {
                let is_long = i % 5 == 4;
                let mut share = vec![0f32; counters];
                // 13: waiting for flights, nanoseconds.
                share[13] = if is_long { 20e6 } else { 1e6 };
                Frame { ms: if is_long { 60.0 } else { 40.0 }, share, reset: i == 30 }
            })
            .collect();
        let text = line(&frames);
        assert!(text.contains("12 long"), "{text}");
        assert!(text.contains("[submit: waiting for flights 1.00 / 20.00 / 1.00 / 1.00 ms]"), "{text}");
        assert!(text.contains("5-8: 11"), "{text}");
    }
}
