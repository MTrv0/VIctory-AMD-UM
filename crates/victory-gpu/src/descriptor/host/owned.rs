//! A recording's views stay with the recording while its thread turns to
//! another (`VICTORY_LIST_VIEWS_OWNED=1`; off unless set; `VICTORY_AB` can
//! flip it while the title runs).
//!
//! A recording is translated a piece at a time (`crate::list::thin`'s chunk)
//! by whichever thread is free, so a thread turns to another recording after
//! many a piece, and [`ListViews`] are per thread: every view the list had
//! made on that thread was made again (the other tree's profile while moving:
//! a tenth of the translating threads' time; here 1.4 to 2.1 pieces a list,
//! the long lists many more). With the switch a thread puts its views down
//! for their recording and takes up those of the one it turns to; a list done
//! empties its views for another.
//!
//! What keeps it right: a recording's views are of records named by their
//! words (entry and generation), and each holds the resource it was made
//! from ([`ListView`]'s `kept`), as while one thread kept them; they are
//! looked at by one thread at a time (a recording is translated by one
//! thread at a time, and the views are taken out of [`PARKED`] whole). They
//! live no longer than their recording: [`list_views_done`] when the list
//! has run, is reset or released (`crate::draw::State`). A recording whose
//! end is never told is let go of once [`PARKED_MOST`] are put down.
//!
//! What it costs: each recording put down keeps its own CPU-only descriptor
//! heap of [`ListViews::SLOTS`] slots (256 KiB at 32 bytes a descriptor),
//! and holds what its views were made from until it is done: at most
//! [`PARKED_MOST`] put down and [`POOL_MOST`] kept empty, about 20 MiB at
//! the most.

use std::sync::Mutex;

use super::ListViews;

/// A switch that is off unless its variable is `1`; with `VICTORY_AB` naming
/// it (diagnostics builds), on and off while the title runs.
macro_rules! asked_for {
    ($name:literal) => {{
        static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
        let asked = ASKED.get_or_init(|| {
            #[cfg(feature = "diagnostics")]
            if let Some(bit) = crate::ab::bit($name) {
                return Err(bit);
            }
            Ok(std::env::var_os($name).is_some_and(|v| v == "1"))
        });
        match *asked {
            Ok(on) => on,
            #[cfg(feature = "diagnostics")]
            Err(bit) => crate::ab::on(bit),
            #[cfg(not(feature = "diagnostics"))]
            Err(_) => false,
        }
    }};
}

/// Recordings' views put down by their threads, those of recordings done
/// while a thread held them, and emptied ones to use again.
static PARKED: Mutex<Option<Parked>> = Mutex::new(None);

#[derive(Default)]
struct Parked {
    by_recording: std::collections::HashMap<u64, ListViews>,
    /// Recordings done while a thread held their views.
    done: std::collections::HashSet<u64>,
    /// Emptied views to use again.
    pool: Vec<ListViews>,
}

// SAFETY: descriptor heaps and the resources views hold are free-threaded;
// a recording's views are used by one thread at a time (taken out whole).
unsafe impl Send for Parked {}

/// Recordings' views put down at most; beyond, one put down is emptied.
const PARKED_MOST: usize = 64;
/// Emptied views kept to use again.
const POOL_MOST: usize = 16;
/// Recordings told done while a thread held their views, at most remembered.
const DONE_MOST: usize = 4096;

/// Whether a recording's views stay with it (`VICTORY_LIST_VIEWS_OWNED`).
pub(crate) fn list_views_owned() -> bool {
    asked_for!("VICTORY_LIST_VIEWS_OWNED")
}

/// Since the start: views taken up again for their recording, and those of
/// a recording not put down (made afresh, or emptied ones of the pool).
pub(crate) static OWNED_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The views of `recording` for this thread, `held` (another recording's,
/// or none) put down. Off: `held` emptied for `recording`, as before.
pub(super) fn switch_list_views(held: Option<ListViews>, recording: u64) -> Option<ListViews> {
    if !list_views_owned() {
        let mut views = match held {
            Some(v) => v,
            None => ListViews::new()?,
        };
        views.recording = recording;
        views.made.clear();
        return Some(views);
    }
    let mut guard = PARKED.lock().unwrap_or_else(|e| e.into_inner());
    let parked = guard.get_or_insert_with(Parked::default);
    let views = parked.switch(held, recording);
    drop(guard);
    if let Some(views) = views {
        return Some(views);
    }
    let mut views = ListViews::new()?;
    views.recording = recording;
    Some(views)
}

impl Parked {
    /// Puts `held` down and takes up `recording`'s: `Some` with views of
    /// `recording` (its own, or emptied ones of the pool given to it),
    /// `None` if new ones are to be made.
    fn switch(&mut self, held: Option<ListViews>, recording: u64) -> Option<ListViews> {
        if let Some(put) = held {
            if self.by_recording.len() >= PARKED_MOST
                && let Some(&other) = self.by_recording.keys().next()
                && let Some(views) = self.by_recording.remove(&other)
            {
                self.empty(views);
            }
            if self.done.remove(&put.recording) {
                self.empty(put);
            } else {
                self.by_recording.insert(put.recording, put);
            }
        }
        if let Some(found) = self.by_recording.remove(&recording) {
            OWNED_COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Some(found);
        }
        OWNED_COUNTS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut views = self.pool.pop()?;
        views.recording = recording;
        Some(views)
    }

    /// `views` emptied (what they held let go) and kept to use again if
    /// there is room.
    fn empty(&mut self, mut views: ListViews) {
        views.made.clear();
        if self.pool.len() < POOL_MOST {
            self.pool.push(views);
        }
    }

    /// `recording` is done.
    fn done(&mut self, recording: u64) {
        match self.by_recording.remove(&recording) {
            Some(views) => self.empty(views),
            // (Held by a thread now, or never made.)
            None => {
                if self.done.len() >= DONE_MOST {
                    self.done.clear();
                }
                self.done.insert(recording);
            }
        }
    }
}

/// `recording` is done (its list has run, is reset or released): its views
/// are emptied for another, now or when the thread holding them puts them
/// down.
pub(crate) fn list_views_done(recording: u64) {
    if recording == 0 || !list_views_owned() {
        return;
    }
    let mut guard = PARKED.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(Parked::default).done(recording);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread that turns to another recording and back takes up the
    /// first's views again; a recording done while a thread held its views
    /// has them emptied when they are put down; one done while put down is
    /// emptied at once; the pool gives emptied views to new recordings.
    #[test]
    fn a_recordings_views_are_taken_up_again() {
        let Some(mut a) = ListViews::new() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let b = ListViews::new().unwrap();
        a.recording = 1;
        a.made.insert([1, 2, 3], test_view());
        let mut parked = Parked::default();
        // Thread one turns from 1 to 2: 2 is new (nothing in the pool).
        assert!(parked.switch(Some(a), 2).is_none());
        let mut b = b;
        b.recording = 2;
        // Thread two (or one) turns from 2 back to 1: 1's views, as made.
        let a = parked.switch(Some(b), 1).expect("1's views");
        assert_eq!(a.recording, 1);
        assert!(a.made.contains_key(&[1, 2, 3]));
        // 2 is told done while put down: emptied into the pool.
        parked.done(2);
        assert_eq!((parked.by_recording.len(), parked.pool.len()), (0, 1));
        // 1 is told done while held: emptied when put down.
        parked.done(1);
        let c = parked.switch(Some(a), 3).expect("an emptied one for 3");
        assert_eq!(c.recording, 3);
        assert!(c.made.is_empty());
        assert_eq!(parked.pool.len(), 1, "1's views, emptied");
        assert!(parked.pool[0].made.is_empty());
        assert!(parked.done.is_empty());
    }

    /// No more than [`PARKED_MOST`] are kept put down.
    #[test]
    fn views_put_down_are_bounded() {
        if ListViews::new().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let mut parked = Parked::default();
        for r in 1..=(PARKED_MOST as u64 + 8) {
            let mut v = ListViews::new().unwrap();
            v.recording = r;
            // Turned to a recording never seen: new views (or the pool's).
            drop(parked.switch(Some(v), u64::MAX - r));
        }
        assert!(parked.by_recording.len() <= PARKED_MOST);
        assert!(parked.pool.len() <= POOL_MOST);
    }

    fn test_view() -> super::super::ListView {
        super::super::ListView {
            view: super::super::View::Constant(0, 256),
            at: 0,
            twin: false,
            kept: None,
            listed: super::super::Listed { kind: None, texture: false, ready: (0, 0, false), tabled: None },
            records: 0,
        }
    }
}
