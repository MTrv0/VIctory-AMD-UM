//! What the process does while a pad's trigger is held:
//! `VICTORY_TRIGGER_WATCH=<file>` (`1`: `trigger-watch.txt` where the
//! process was started). Nothing starts unless it is set.
//!
//! A thread looks every 2 ms at which triggers are held and how many frames
//! were shown (both told by the caller). From a trigger's pull until 1.5 s
//! after the last one is let go is a *press*. For each press one line goes
//! to the log: how long each trigger was held, the frames' times at rest
//! before it, with the left trigger alone, the right alone, both, and in the
//! time after, and each long frame with where it lies from the pull before
//! it. Beside that the stacks of the busiest threads are sampled: every
//! 100 ms at rest, every 10 ms in a press, every 4 ms while a frame is
//! overdue (none shown for 120 ms; for 2 s at most; "stalled" outside a
//! press), counted by which of
//! those it was, and written to the file at each press's end:
//!
//! `frames <class> <count> <median ms> <p95> <longest>` (the whole run),
//! `rounds <class> <count>`, `thread <id> <start> <cpu ms> <name>`, then
//! `stack <thread> <class> <count> <frame>;<frame>;...` (innermost first;
//! our own functions by name, others as `module+rva`).
//!
//! What is held more often in a press than at rest is what the press costs;
//! what a thread stands at while a frame is overdue is what froze it.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::Write;
use std::time::{Duration, Instant};

use crate::crash::locate;
use crate::profile::{Thread, choose};
use crate::stacks::frames_of;

/// What the caller says of now.
#[derive(Clone, Copy, Default)]
pub struct Moment {
    /// [`LEFT`] and [`RIGHT`], each set while that trigger is held.
    pub held: u32,
    /// Frames shown so far.
    pub shows: u64,
}

/// The left trigger in [`Moment::held`].
pub const LEFT: u32 = 1;
/// The right trigger in [`Moment::held`].
pub const RIGHT: u32 = 2;

const TICK: Duration = Duration::from_millis(2);
/// A press goes on this long after the last trigger was let go.
const AFTER: Duration = Duration::from_millis(1500);
/// No frame shown for this long: one is overdue.
const OVERDUE: Duration = Duration::from_millis(120);
/// An overdue frame is sampled no longer than this (a load is not a freeze).
const OVERDUE_MOST: Duration = Duration::from_secs(2);
/// Frames at rest kept for the line of the next press.
const REST: usize = 120;
/// A frame over this, and over twice the median at rest, is told by itself.
const LONG_MS: f32 = 100.0;
/// The long frames a line tells at most.
const LONG_MOST: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Class {
    Rest,
    Left,
    Right,
    Both,
    After,
    Overdue,
    /// A frame overdue outside a press (a load, or a hitch of another kind).
    Stalled,
}

impl Class {
    const ALL: [Class; 7] =
        [Class::Rest, Class::Left, Class::Right, Class::Both, Class::After, Class::Overdue, Class::Stalled];

    fn name(self) -> &'static str {
        match self {
            Class::Rest => "rest",
            Class::Left => "left",
            Class::Right => "right",
            Class::Both => "both",
            Class::After => "after",
            Class::Overdue => "overdue",
            Class::Stalled => "stalled",
        }
    }

    /// How often stacks are sampled in it.
    fn every(self) -> Duration {
        Duration::from_millis(match self {
            Class::Rest => 100,
            Class::Overdue | Class::Stalled => 4,
            _ => 10,
        })
    }

    fn of(held: u32) -> Class {
        match (held & LEFT != 0, held & RIGHT != 0) {
            (true, true) => Class::Both,
            (true, false) => Class::Left,
            (false, true) => Class::Right,
            (false, false) => Class::After,
        }
    }
}

/// A long frame of a press.
struct Long {
    ms: f32,
    class: Class,
    /// The pull before the frame's end: which trigger (0 left, 1 right), its
    /// number in the press, and the ms from it to the frame's beginning
    /// (negative: the pull came in the frame).
    pull: Option<(usize, u32, f32)>,
}

struct Press {
    began: Instant,
    /// Since when no trigger is held.
    released: Option<Instant>,
    /// How long each trigger was held, and how often pulled.
    held: [Duration; 2],
    pulls: [u32; 2],
    /// The last pull: which trigger, its number, when.
    pulled: Option<(usize, u32, Instant)>,
    rest: Vec<f32>,
    /// Frames with the left trigger alone, the right alone, both, after.
    frames: [Vec<f32>; 4],
    long: Vec<Long>,
    longs: usize,
}

/// What a look at the moment gave.
#[derive(Default)]
struct Look {
    /// A press began.
    began: bool,
    /// A press ended.
    ended: Option<Press>,
    /// What stacks sampled now are counted under; `None` before the first
    /// frame and in a pause.
    class: Option<Class>,
}

/// The presses and the frames, apart from the sampling.
struct Watch {
    last: Instant,
    held: u32,
    shows: u64,
    /// Whether a frame was shown since we began, and when the last one was.
    shown: bool,
    shown_at: Instant,
    press: Option<Press>,
    rest: VecDeque<f32>,
    /// Every frame's time by its class, the whole run.
    all: HashMap<Class, Vec<f32>>,
}

impl Watch {
    fn new(now: Instant) -> Watch {
        Watch {
            last: now,
            held: 0,
            shows: 0,
            shown: false,
            shown_at: now,
            press: None,
            rest: VecDeque::new(),
            all: HashMap::new(),
        }
    }

    fn look(&mut self, now: Instant, m: Moment) -> Look {
        let mut look = Look::default();
        let passed = now - self.last;
        self.last = now;
        // The time held, by what was held until now.
        if let Some(press) = &mut self.press {
            for (i, bit) in [LEFT, RIGHT].into_iter().enumerate() {
                if self.held & bit != 0 {
                    press.held[i] += passed;
                }
            }
        }
        // Pulls: a press begins with the first.
        for (i, bit) in [LEFT, RIGHT].into_iter().enumerate() {
            if m.held & bit != 0 && self.held & bit == 0 {
                let press = self.press.get_or_insert_with(|| {
                    look.began = true;
                    Press {
                        began: now,
                        released: None,
                        held: [Duration::ZERO; 2],
                        pulls: [0; 2],
                        pulled: None,
                        rest: self.rest.iter().copied().collect(),
                        frames: Default::default(),
                        long: Vec::new(),
                        longs: 0,
                    }
                });
                press.pulls[i] += 1;
                press.pulled = Some((i, press.pulls[i], now));
            }
        }
        self.held = m.held;
        // Frames shown since the last look, under what is held now.
        if m.shows != self.shows {
            let frames = m.shows.wrapping_sub(self.shows).min(8);
            let ms = (now - self.shown_at).as_secs_f32() * 1000.0 / frames as f32;
            let began = self.shown_at;
            if self.shown {
                for _ in 0..frames {
                    self.frame(ms, began);
                }
            }
            self.shows = m.shows;
            self.shown = true;
            self.shown_at = now;
        }
        // The press ends when nothing was held for long enough.
        if let Some(press) = &mut self.press {
            if m.held != 0 {
                press.released = None;
            } else if now - *press.released.get_or_insert(now) >= AFTER {
                look.ended = self.press.take();
                self.rest.clear();
            }
        }
        let since = now - self.shown_at;
        look.class = match &self.press {
            _ if !self.shown || since > OVERDUE_MOST => None,
            Some(_) if since > OVERDUE => Some(Class::Overdue),
            None if since > OVERDUE => Some(Class::Stalled),
            Some(_) => Some(Class::of(self.held)),
            None => Some(Class::Rest),
        };
        look
    }

    /// One frame of `ms` that began at `began`.
    fn frame(&mut self, ms: f32, began: Instant) {
        let Some(press) = &mut self.press else {
            if self.rest.len() == REST {
                self.rest.pop_front();
            }
            self.rest.push_back(ms);
            self.all.entry(Class::Rest).or_default().push(ms);
            return;
        };
        let class = Class::of(self.held);
        let at = match class {
            Class::Left => 0,
            Class::Right => 1,
            Class::Both => 2,
            _ => 3,
        };
        press.frames[at].push(ms);
        self.all.entry(class).or_default().push(ms);
        let usual = spread(&mut press.rest.clone()).map_or(0.0, |s| s.1);
        if ms > LONG_MS.max(2.0 * usual) {
            press.longs += 1;
            if press.long.len() < LONG_MOST {
                let pull = press.pulled.map(|(which, n, at)| {
                    let ms = if began >= at {
                        (began - at).as_secs_f32() * 1000.0
                    } else {
                        -(at - began).as_secs_f32() * 1000.0
                    };
                    (which, n, ms)
                });
                press.long.push(Long { ms, class, pull });
            }
        }
    }
}

/// Of frame times (sorted here): how many, the median, the 95th percentile
/// and the longest.
fn spread(times: &mut [f32]) -> Option<(usize, f32, f32, f32)> {
    if times.is_empty() {
        return None;
    }
    times.sort_unstable_by(f32::total_cmp);
    let at = |q: f32| times[((times.len() - 1) as f32 * q).round() as usize];
    Some((times.len(), at(0.5), at(0.95), times[times.len() - 1]))
}

/// A press's line: `number` of the run, `at` seconds after the start;
/// `before` and `during` are the caller's notes on the time at rest and on
/// the press.
fn line(press: &mut Press, number: u32, at: f32, before: &str, during: &str) -> String {
    let mut text = format!(
        "trigger watch (VICTORY_TRIGGER_WATCH): press {number} at {at:.1} s, {:.1} s long: the left trigger held {:.1} s in {} pulls, the right {:.1} s in {}; frames",
        press.released.unwrap_or(press.began).duration_since(press.began).as_secs_f32(),
        press.held[0].as_secs_f32(),
        press.pulls[0],
        press.held[1].as_secs_f32(),
        press.pulls[1],
    );
    let names = ["with the left alone", "with the right alone", "with both", "in the 1.5 s after"];
    let groups = std::iter::once(("at rest before", &mut press.rest)).chain(names.into_iter().zip(&mut press.frames));
    for (name, times) in groups {
        match spread(times) {
            Some((n, median, _, longest)) => {
                let _ = write!(text, " {name}: {n}, median {median:.1} ms, the longest {longest:.1};");
            }
            None => {
                let _ = write!(text, " {name}: none;");
            }
        }
    }
    let _ = write!(text, " long frames: {}", press.longs);
    for long in &press.long {
        let _ = write!(text, ", {:.0} ms ({})", long.ms, long.class.name());
        if let Some((which, n, ms)) = long.pull {
            let trigger = ["left", "right"][which];
            if ms >= 0.0 {
                let _ = write!(text, " begun {ms:.0} ms after pull {n} of the {trigger}");
            } else {
                let _ = write!(text, " in which pull {n} of the {trigger} came after {:.0} ms", -ms);
            }
        }
    }
    let _ = write!(text, "; at rest before it: {before}; in it: {during}");
    text
}

/// Where the stacks go, by what `VICTORY_TRIGGER_WATCH` says.
fn asked(value: &str) -> Option<String> {
    match value.trim() {
        "" | "0" => None,
        "1" => Some("trigger-watch.txt".to_string()),
        file => Some(file.to_string()),
    }
}

/// Whether the watch is asked for (`VICTORY_TRIGGER_WATCH`).
pub fn trigger_watch_asked() -> bool {
    std::env::var("VICTORY_TRIGGER_WATCH").is_ok_and(|v| asked(&v).is_some())
}

/// Reads `VICTORY_TRIGGER_WATCH` and, if set, starts the thread that
/// watches. `moment` is asked every 2 ms; `notes` at each press's beginning
/// and end: what the caller counted since it was last asked.
pub fn watch_triggers(moment: fn() -> Moment, notes: fn() -> String) {
    let Some(file) = std::env::var("VICTORY_TRIGGER_WATCH").ok().and_then(|v| asked(&v)) else {
        return;
    };
    tracing::info!(file, "the trigger watch is on (VICTORY_TRIGGER_WATCH): a line for every press, the stacks in the file");
    let spawned = std::thread::Builder::new().name("trigger watch".into()).spawn(move || watch(&file, moment, notes));
    if let Err(e) = spawned {
        tracing::warn!("the trigger watch did not start: {e}");
    }
}

fn watch(file: &str, moment: fn() -> Moment, notes: fn() -> String) {
    let start = Instant::now();
    let mut watch = Watch::new(start);
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut chosen: Vec<u32> = Vec::new();
    let mut counts: HashMap<(u32, Class, Vec<u64>), u64> = HashMap::new();
    let mut rounds: HashMap<Class, u64> = HashMap::new();
    let mut names = Names::default();
    let mut choose_at = start;
    let mut sampled = start;
    let mut presses = 0u32;
    let mut before = String::new();
    loop {
        let now = Instant::now();
        let look = watch.look(now, moment());
        if look.began {
            before = notes();
        }
        if let Some(mut press) = look.ended {
            presses += 1;
            let at = (press.began - start).as_secs_f32();
            tracing::info!("{}", line(&mut press, presses, at, &before, &notes()));
            if let Err(e) = write(file, &mut watch.all, &rounds, &threads, &counts, &mut names) {
                tracing::warn!(file, "the trigger watch's stacks were not written: {e}");
            }
        }
        if let Some(class) = look.class
            && now >= sampled + class.every()
        {
            sampled = now;
            // The threads that ran most in the last second; kept while a
            // frame is overdue, when the ones that stand are the ones wanted.
            if now >= choose_at && !matches!(class, Class::Overdue | Class::Stalled) {
                choose_at = now + Duration::from_secs(1);
                choose(&mut threads, &mut chosen);
            }
            *rounds.entry(class).or_default() += 1;
            for id in &chosen {
                if let Some(t) = threads.get_mut(id) {
                    let (frames, _) = frames_of(t.handle);
                    t.samples += 1;
                    if !frames.is_empty() {
                        *counts.entry((*id, class, frames)).or_default() += 1;
                    }
                }
            }
        }
        std::thread::sleep(TICK.saturating_sub(now.elapsed()));
    }
}

fn write(
    file: &str,
    all: &mut HashMap<Class, Vec<f32>>,
    rounds: &HashMap<Class, u64>,
    threads: &HashMap<u32, Thread>,
    counts: &HashMap<(u32, Class, Vec<u64>), u64>,
    names: &mut Names,
) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(file)?);
    for class in Class::ALL {
        if let Some((n, median, p95, longest)) = all.get_mut(&class).and_then(|t| spread(&mut t.clone())) {
            writeln!(out, "frames {} {n} {median:.1} {p95:.1} {longest:.1}", class.name())?;
        }
        writeln!(out, "rounds {} {}", class.name(), rounds.get(&class).copied().unwrap_or(0))?;
    }
    for (id, t) in threads.iter().filter(|(_, t)| t.samples > 0) {
        writeln!(out, "thread {id} {} {} {}", t.start, (t.now - t.first) / 10_000, t.name)?;
    }
    for ((id, class, frames), n) in counts {
        write!(out, "stack {id} {} {n} ", class.name())?;
        for f in frames {
            write!(out, "{};", names.of(*f as usize))?;
        }
        writeln!(out)?;
    }
    out.flush()
}

/// Names of addresses: our own functions by their names, the rest as
/// `module+rva`.
#[derive(Default)]
pub(crate) struct Names {
    known: HashMap<usize, String>,
    /// The system's symbol library, asked for at the first write.
    symbols: Option<Option<Symbols>>,
}

struct Symbols {
    from_address: unsafe extern "system" fn(*mut std::ffi::c_void, u64, *mut u64, *mut u8) -> i32,
    process: *mut std::ffi::c_void,
    /// Our own program's memory.
    ours: std::ops::Range<usize>,
}

impl Symbols {
    fn load() -> Option<Symbols> {
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        type Initialize = unsafe extern "system" fn(*mut std::ffi::c_void, *const u16, i32) -> i32;
        type Options = unsafe extern "system" fn(u32) -> u32;
        // SAFETY: the system's own library and functions, by their names and
        // signatures; our program's headers, mapped for the process's life.
        unsafe {
            let module = LoadLibraryExA(c"dbghelp.dll".as_ptr().cast(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let options: Options = std::mem::transmute(GetProcAddress(module, c"SymSetOptions".as_ptr().cast())?);
            let initialize: Initialize = std::mem::transmute(GetProcAddress(module, c"SymInitializeW".as_ptr().cast())?);
            let from_address = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(*mut std::ffi::c_void, u64, *mut u64, *mut u8) -> i32,
            >(GetProcAddress(module, c"SymFromAddr".as_ptr().cast())?);
            let process = GetCurrentProcess();
            // Undecorated names, loaded when asked for, no dialogs.
            options(0x2 | 0x4 | 0x200);
            // Our symbols lie beside the program. (It fails if the library
            // was set up before: then it is there.)
            let beside = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())).unwrap_or_default();
            let beside: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(beside.as_os_str()).chain([0]).collect();
            initialize(process, beside.as_ptr(), 1);
            let base = GetModuleHandleW(std::ptr::null()) as usize;
            // The image's size, from its optional header.
            let header = base + (base as *const u8).add(0x3c).cast::<u32>().read_unaligned() as usize;
            let size = (header as *const u8).add(0x50).cast::<u32>().read_unaligned() as usize;
            Some(Symbols {
                from_address,
                process,
                ours: base..base + size,
            })
        }
    }

    fn name(&self, address: usize) -> Option<String> {
        if !self.ours.contains(&address) {
            return None;
        }
        // `SYMBOL_INFO`: 88 bytes with the name's first character at 84.
        const NAME: usize = 84;
        const ROOM: usize = 512;
        let mut info = [0u64; (NAME + ROOM) / 8 + 1];
        let at = info.as_mut_ptr().cast::<u8>();
        let mut off = 0u64;
        // SAFETY: a buffer of the structure's size and the name's, its size
        // fields set as asked.
        unsafe {
            at.cast::<u32>().write(88);
            at.add(80).cast::<u32>().write(ROOM as u32);
            // A return address: the call is the instruction before it.
            if (self.from_address)(self.process, address as u64 - 1, &mut off, at) == 0 {
                return None;
            }
            let name = std::ffi::CStr::from_ptr(at.add(NAME).cast());
            Some(name.to_string_lossy().into_owned())
        }
    }
}

impl Names {
    pub(crate) fn of(&mut self, address: usize) -> &str {
        let symbols = self.symbols.get_or_insert_with(Symbols::load);
        self.known.entry(address).or_insert_with(|| {
            symbols.as_ref().and_then(|s| s.name(address)).unwrap_or_else(|| locate(address))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Runs the watch from `from` ms to `to` in looks 2 ms apart, a frame
    /// shown every `frame` ms, with `held`; the presses that ended.
    fn run(watch: &mut Watch, start: Instant, shows: &mut u64, from: u64, to: u64, frame: u64, held: u32) -> Vec<Press> {
        let mut ended = Vec::new();
        for t in (from..to).step_by(2) {
            if t % frame == 0 {
                *shows += 1;
            }
            ended.extend(watch.look(start + ms(t), Moment { held, shows: *shows }).ended);
        }
        ended
    }

    #[test]
    fn what_is_asked_names_the_file_or_nothing() {
        assert_eq!(asked(""), None);
        assert_eq!(asked("0"), None);
        assert_eq!(asked(" 1 "), Some("trigger-watch.txt".to_string()));
        assert_eq!(asked("target\\runs\\triggers.stacks"), Some("target\\runs\\triggers.stacks".to_string()));
    }

    #[test]
    fn a_press_is_from_the_first_pull_until_after_the_last_release() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        let mut shows = 0;
        // Two seconds at rest, frames of 40 ms.
        assert!(run(&mut watch, start, &mut shows, 0, 2000, 40, 0).is_empty());
        assert!(watch.press.is_none());
        // The left trigger for a second, then both for half a second with
        // frames of 60 ms, the left alone again, then nothing.
        assert!(run(&mut watch, start, &mut shows, 2000, 3000, 40, LEFT).is_empty());
        assert!(run(&mut watch, start, &mut shows, 3000, 3480, 60, LEFT | RIGHT).is_empty());
        assert!(run(&mut watch, start, &mut shows, 3480, 4000, 40, LEFT).is_empty());
        // Let go: the press goes on for 1.5 s, and ends once.
        assert!(run(&mut watch, start, &mut shows, 4000, 5490, 40, 0).is_empty());
        let mut ended = run(&mut watch, start, &mut shows, 5490, 6000, 40, 0);
        assert_eq!(ended.len(), 1);
        let press = &mut ended[0];
        assert_eq!(press.pulls, [1, 1]);
        assert!((press.held[0].as_secs_f32() - 2.0).abs() < 0.01, "{:?}", press.held);
        assert!((press.held[1].as_secs_f32() - 0.48).abs() < 0.01, "{:?}", press.held);
        // The frames by what was held when they were shown.
        assert_eq!(spread(&mut press.rest).map(|s| (s.1, s.3)), Some((40.0, 40.0)));
        assert_eq!(spread(&mut press.frames[2]).map(|s| s.1), Some(60.0));
        assert!(press.frames[1].is_empty());
        assert!(press.frames[0].len() > 30 && press.frames[3].len() > 30);
        assert_eq!(press.longs, 0);
        // The frames at rest start anew behind a press.
        assert!(watch.rest.len() < 20);
        let text = line(press, 1, 2.0, "nothing", "something");
        assert!(text.contains("press 1 at 2.0 s, 2.0 s long: the left trigger held 2.0 s in 1 pulls, the right 0.5 s in 1;"), "{text}");
        assert!(text.contains("with the right alone: none;"), "{text}");
        assert!(text.contains("with both: 8, median 60.0 ms, the longest 60.0;"), "{text}");
        assert!(text.ends_with("long frames: 0; at rest before it: nothing; in it: something"), "{text}");
    }

    #[test]
    fn a_long_frame_is_told_with_the_pull_before_it() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        let mut shows = 0;
        run(&mut watch, start, &mut shows, 0, 1000, 40, 0);
        // The right trigger at 1,010 ms; the frame begun at 960 ends at 2,000.
        let mut look = |t: u64, held: u32, shows: u64| watch.look(start + ms(t), Moment { held, shows });
        assert!(look(1010, RIGHT, shows).began);
        // No frame for 120 ms: overdue; for 2 s: no longer sampled.
        assert_eq!(look(1050, RIGHT, shows).class, Some(Class::Right));
        assert_eq!(look(1200, RIGHT, shows).class, Some(Class::Overdue));
        assert_eq!(look(2000, RIGHT, shows + 1).class, Some(Class::Right));
        assert_eq!(look(4100, RIGHT, shows + 1).class, None);
        let press = watch.press.as_mut().unwrap();
        assert_eq!(press.longs, 1);
        assert_eq!((press.long[0].ms, press.long[0].class), (1040.0, Class::Right));
        assert_eq!(press.long[0].pull, Some((1, 1, -50.0)));
        let text = line(press, 2, 1.0, "", "");
        assert!(text.contains("long frames: 1, 1040 ms (right) in which pull 1 of the right came after 50 ms;"), "{text}");
    }

    #[test]
    fn nothing_is_sampled_before_the_first_frame() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        assert_eq!(watch.look(start + ms(500), Moment::default()).class, None);
        assert_eq!(watch.look(start + ms(502), Moment { held: 0, shows: 1 }).class, Some(Class::Rest));
        // The time before the first frame is no frame's.
        assert!(watch.rest.is_empty());
    }

    /// The whole of it in this process: a thread that works, frames shown,
    /// the right trigger for a while; the file then has the frames by their
    /// classes and that thread's stacks.
    #[test]
    fn a_press_writes_its_frames_and_stacks() {
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
        static HELD: AtomicU32 = AtomicU32::new(0);
        static SHOWS: AtomicU64 = AtomicU64::new(0);
        static STOP: AtomicBool = AtomicBool::new(false);
        let file = std::env::temp_dir().join(format!("trigger-watch-test-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let name = file.to_string_lossy().into_owned();
        std::thread::spawn(move || {
            watch(&name, || Moment { held: HELD.load(Relaxed), shows: SHOWS.load(Relaxed) }, || "notes".to_string())
        });
        let worker = std::thread::spawn(|| {
            let mut n = 0u64;
            while !STOP.load(Relaxed) {
                n = std::hint::black_box(n.wrapping_mul(31).wrapping_add(7));
            }
        });
        let frames = |held: u32, n: u32| {
            HELD.store(held, Relaxed);
            for _ in 0..n {
                std::thread::sleep(ms(10));
                SHOWS.fetch_add(1, Relaxed);
            }
        };
        // At rest (the busiest threads are chosen in it), the trigger, after.
        frames(0, 130);
        frames(RIGHT, 40);
        frames(0, 170);
        let began = Instant::now();
        while !file.exists() && began.elapsed() < Duration::from_secs(10) {
            frames(0, 10);
        }
        std::thread::sleep(ms(200));
        STOP.store(true, Relaxed);
        worker.join().unwrap();
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        for wanted in ["frames rest ", "frames right ", "frames after ", "rounds right ", "thread ", "stack "] {
            assert!(text.lines().any(|l| l.starts_with(wanted)), "no line \"{wanted}\" in:\n{text}");
        }
        let sampled = |class: &str| -> u64 {
            let rounds = text.lines().find_map(|l| l.strip_prefix(&format!("rounds {class} ")));
            rounds.and_then(|n| n.parse().ok()).unwrap_or(0)
        };
        // Every 10 ms in the press, every 100 ms at rest.
        assert!(sampled("right") >= 10, "{text}");
        assert!(sampled("rest") >= 5 && sampled("rest") < sampled("right") + sampled("after"), "{text}");
        assert!(text.lines().any(|l| l.starts_with("stack ") && l.contains(" right ")), "{text}");
    }

    #[test]
    fn our_own_functions_have_names() {
        let mut names = Names::default();
        let here = our_own_functions_have_names as *const () as usize + 1;
        let name = names.of(here).to_string();
        // With the symbols beside the test program a name; without them the
        // module and the place in it.
        assert!(name.contains("our_own_functions_have_names") || name.contains('+'), "{name}");
    }
}
