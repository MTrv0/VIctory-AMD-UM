//! Slots left showing another texture after their swap was lost
//! (`VICTORY_KEPT_SWEEP`; from another line's 7b0084ab and 0cccaf65).
//!
//! A slot written with a view of another texture of the same kind goes on
//! showing the old one until the new one is made and uploaded
//! (`VICTORY_KEEP_SHOWN`): as the title wrote it ([`HostHeap::mirror`]) or as
//! the texture pass took it ([`HostHeap::show_later`]). A swap is made only by
//! a flip ([`HostHeap::texture_slots_flip`]), and a flip is let go when the
//! record was written again, when the texture's memory was unmapped by then,
//! when the host could not make the view, or never comes (a list whose steps
//! never ran, an upload job that did not end). The write was marked done when
//! the upload was recorded: nothing brought the slot back to the queue, and it
//! showed the other texture for the rest of the run. In the other line a
//! character's forearms showed a normal map's flat blue in some runs and
//! tattooed skin in others.
//!
//! Such slots are kept here with the frame they were first so, and queued in
//! the order they are due in, so that each frame's sweep takes only those
//! whose time has come. One still showing the other texture so many frames
//! on, with the title's record as it was, is a lost swap: counted once (and
//! named, the first ones), and with `VICTORY_KEPT_SWEEP=<frames>` made from its
//! new view. Not slots of the same texture at another size, which stand for
//! it while the card is full.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[cfg(feature = "diagnostics")]
use super::note_before;
use super::{HostHeap, View, make, neutral_for, null_view, record_key, view_at};

/// A slot that goes on showing another texture than the record at `handle`
/// (key `key`) views: the frame it was first so, why the swap that was to
/// end it was let go (if one was), and how many times the sweep found it so
/// already.
#[derive(Clone, Debug, PartialEq)]
struct Holding {
    handle: u64,
    key: u64,
    since: u64,
    why: &'static str,
    looks: u32,
}

/// The slots kept so, by heap (its address) and slot, and the same in the
/// order the sweep is to look at them (the frame it is due in, heap, slot and
/// record key).
#[derive(Default)]
struct Holdings {
    by_slot: HashMap<(usize, u32), Holding>,
    order: VecDeque<(u64, usize, u32, u64)>,
}

impl Holdings {
    /// Slot `index` of `heap` shows another texture than the record at
    /// `handle` (key `key`) views, since `frame`; looked at `after` frames
    /// on. Kept from the first time it was so for that record.
    fn hold(&mut self, heap: usize, index: u32, handle: u64, key: u64, frame: u64, after: u64) {
        if self.by_slot.get(&(heap, index)).is_some_and(|h| h.key == key) {
            return;
        }
        self.by_slot.insert((heap, index), Holding { handle, key, since: frame, why: "no swap came", looks: 0 });
        self.order.push_back((frame + after, heap, index, key));
    }

    /// The same slot again after a look, due in `due`: unless it was held
    /// anew meanwhile.
    fn again(&mut self, heap: usize, index: u32, holding: Holding, due: u64) {
        if self.by_slot.contains_key(&(heap, index)) {
            return;
        }
        self.order.push_back((due, heap, index, holding.key));
        self.by_slot.insert((heap, index), holding);
    }

    /// Why the flip of slot `index` of `heap` to record `key` was let go.
    fn lost(&mut self, heap: usize, index: u32, key: u64, why: &'static str) {
        if let Some(h) = self.by_slot.get_mut(&(heap, index))
            && h.key == key
        {
            h.why = why;
        }
    }

    /// The slots of `heap` whose time has come by `frame`, taken out; and
    /// how many places of the queue were looked at. A place whose slot was
    /// held anew since (another key) is dropped: the new one has its own.
    fn due(&mut self, heap: usize, frame: u64) -> (Vec<(u32, Holding)>, u64) {
        let (mut due, mut others, mut looked) = (Vec::new(), Vec::new(), 0u64);
        while let Some(&(at, h, index, key)) = self.order.front() {
            if at > frame {
                break;
            }
            self.order.pop_front();
            looked += 1;
            if h != heap {
                others.push((at, h, index, key));
                continue;
            }
            if self.by_slot.get(&(h, index)).is_some_and(|k| k.key == key)
                && let Some(holding) = self.by_slot.remove(&(h, index))
            {
                due.push((index, holding));
            }
        }
        // (Another heap's, put back: a title has one view heap.)
        for other in others.into_iter().rev() {
            self.order.push_front(other);
        }
        (due, looked)
    }

    /// Slots found to show another texture at a look and still kept.
    fn lost_now(&self) -> usize {
        self.by_slot.values().filter(|h| h.looks > 0).count()
    }
}

static HOLDING: Mutex<Option<Holdings>> = Mutex::new(None);

fn with_holding<T>(f: impl FnOnce(&mut Holdings) -> T) -> T {
    let mut holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    f(holding.get_or_insert_with(Holdings::default))
}

/// Since the start: lost swaps (a slot still showing the texture it showed
/// before its new one [`kept_sweep`] frames on, each slot and record once);
/// of them made from their new view; whose new texture had no host copy yet
/// (left as they were; each once); given the neutral texture (the host could
/// not make the view); flips let go because the host could not make the
/// view; looks again at slots found lost before; of those, shown with their
/// own texture at a later look.
static SWEPT: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The sweep's own clock, since the start: frames it ran in, nanoseconds,
/// the longest, and places of the queue it looked at.
static SWEEP_TIME: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The frames after which a slot still showing the texture it showed before
/// its new one, with the title's record unchanged, is taken for a lost swap,
/// and whether it is then made from its new view (`VICTORY_KEPT_SWEEP=<frames>`)
/// or only counted and named (`0`, unset: here the default, for a run to say
/// first whether lost swaps happen here at all). With `VICTORY_AB` naming
/// it, on is the remaking at the frames given (120 unless set).
fn kept_sweep() -> (u64, bool) {
    static SWEEP: std::sync::OnceLock<(u64, bool)> = std::sync::OnceLock::new();
    let (frames, remake) = *SWEEP.get_or_init(|| sweep_asked(std::env::var("VICTORY_KEPT_SWEEP").ok().as_deref()));
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_KEPT_SWEEP") {
        return (frames, on);
    }
    (frames, remake)
}

/// [`kept_sweep`] from the switch's text.
fn sweep_asked(text: Option<&str>) -> (u64, bool) {
    const FRAMES: u64 = 120;
    match text.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) | None => (FRAMES, false),
        Some(frames) => (frames, true),
    }
}

/// Why the flip of slot `index` of `heap` to record `key` was let go, for
/// the slot's line if its swap turns out lost.
pub(super) fn flip_lost(heap: usize, index: u32, key: u64, why: &'static str) {
    with_holding(|kept| kept.lost(heap, index, key, why));
}

/// [`flip_lost`] because the host could not make the view at the swap.
pub(super) fn flip_unmade(heap: usize, index: u32, key: u64) {
    SWEPT[3].fetch_add(1, Relaxed);
    flip_lost(heap, index, key, "the host could not make its view at the swap");
}

/// The shape of the view record `key` names, for the lines: size, format,
/// levels and address of a placed texture.
fn shape(key: u64) -> String {
    match view_at(key as u32, (key >> 32) as u32) {
        Some(View::Placed(false, resource, desc)) => format!(
            "{}x{} f{} levels {} at {:#x}",
            resource[4],
            resource[6],
            resource[8],
            resource[7] >> 16,
            u64::from(desc[10]) | u64::from(desc[11]) << 32
        ),
        Some(other) => format!("{other:?}").chars().take(80).collect(),
        None => "nothing".into(),
    }
}

/// Whether the texture `view` shows has its host copy (none is made here:
/// the card may have no room for it).
fn has_copy(view: &View) -> bool {
    match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::resource::texture_at_made(address, resource).and_then(crate::resource::made_copy).is_some()
        }
        View::Shader(r, _) => crate::resource::made_copy(*r as crate::object::This).is_some(),
        _ => false,
    }
}

/// Whether a slot whose swap was lost is made from its new view only when
/// that texture's host copy is safe to show (`VICTORY_KEPT_SWEEP_SAFE=1`;
/// off: when it is made, as before; A/B-able).
///
/// [`has_copy`] says a host copy is there, not that anything was put in it
/// nor that the lists sent before it was made have run. The title's own
/// writes are held back for both (`super::show_new_later`,
/// `super::flip_after_upload`); the sweep made the slot at once: a copy no
/// upload had filled shows its block's leftovers (another texture's tiles),
/// and one made that moment in a block is what the device was lost on
/// (`crate::pool::begun_before`). With this on such a slot is left as it is
/// and looked at again, like one with no host copy.
fn sweep_safe() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_KEPT_SWEEP_SAFE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEPT_SWEEP_SAFE").is_some_and(|v| v == "1"))
}

/// Slots [`sweep_safe`] left as they were, since the start: their new
/// texture was made while lists sent before it may still run, and no upload
/// into it had run.
static HELD_BACK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether the host copy of the texture `view` shows ([`has_copy`]) may be
/// shown by a swept slot now ([`sweep_safe`]). Nothing is made here.
#[cfg(windows)]
fn copy_safe(view: &View) -> bool {
    let this = match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::resource::texture_at_made(address, resource)
        }
        View::Shader(r, _) => Some(*r as crate::object::This),
        _ => None,
    };
    let Some(copy) = this.and_then(crate::resource::made_copy) else {
        return false;
    };
    if crate::pool::begun_before(&copy.texture).is_some() {
        HELD_BACK[0].fetch_add(1, Relaxed);
        return false;
    }
    if super::texture_not_filled_yet(view, crate::host::submissions().1) {
        HELD_BACK[1].fetch_add(1, Relaxed);
        return false;
    }
    true
}

#[cfg(not(windows))]
fn copy_safe(_: &View) -> bool {
    true
}

impl HostHeap {
    /// Slot `index` goes on showing another texture than the one the record
    /// at `handle` (key `key`) views, until that one is made. Under the
    /// slot's lock.
    pub(super) fn hold(&self, index: u32, handle: u64, key: u64) {
        let heap = std::ptr::from_ref(self) as usize;
        let frames = kept_sweep().0;
        with_holding(|kept| kept.hold(heap, index, handle, key, crate::frame::current(), frames));
    }

    /// The slots of this heap kept showing another texture whose time has
    /// come: one whose swap came, or that was written again, is let go; one
    /// still so, with the title's record as it was, is a lost swap. Counted
    /// once and looked at again as many frames later; with the remaking on
    /// it is made from its new view if that texture has its host copy (the
    /// neutral texture if the host cannot make the view) and its texture is
    /// due again, so that the texture pass uploads what it holds. Once a
    /// frame, from the first texture pass in it (or an upload thread's
    /// `flip_now`).
    pub(super) fn sweep_kept(&self) {
        static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if LAST.swap(frame, Relaxed) == frame {
            return;
        }
        let began = std::time::Instant::now();
        let heap = std::ptr::from_ref(self) as usize;
        let (frames, remake) = kept_sweep();
        // (Taken out under the map's lock, looked at under each slot's.)
        let (lost, looked) = with_holding(|kept| kept.due(heap, frame));
        if lost.is_empty() && looked == 0 {
            return;
        }
        let (mut due, mut again) = (Vec::new(), Vec::new());
        for (index, holding) in lost {
            let key = holding.key;
            let _made = self.made.lock(index);
            let Some(shown) = self.made.get(index) else {
                continue;
            };
            // Swapped, showing nothing of another texture any more, or
            // written again (that write is in the queue).
            if shown == key || shown == 0 || record_key(holding.handle) != key {
                if holding.looks > 0 && shown == key {
                    SWEPT[6].fetch_add(1, Relaxed);
                }
                continue;
            }
            let view = view_at(key as u32, (key >> 32) as u32);
            // (Only a slot about to be made is asked: the counts are of those.)
            let copy = view.as_ref().is_some_and(|view| has_copy(view) && (!remake || !sweep_safe() || copy_safe(view)));
            if holding.looks > 0 {
                SWEPT[5].fetch_add(1, Relaxed);
            } else {
                let n = SWEPT[0].fetch_add(1, Relaxed) + 1;
                if n <= 16 || n.is_power_of_two() {
                    tracing::warn!(
                        lost = n,
                        slot = index,
                        frames = frame.saturating_sub(holding.since),
                        why = holding.why,
                        shown = %shape(shown),
                        new = %shape(key),
                        new_has_host_copy = copy,
                        remade = remake && copy,
                        "a slot still showed the texture it showed before its new one: its swap was lost (VICTORY_KEPT_SWEEP)"
                    );
                }
            }
            if !remake || !copy {
                // Left as it is and looked at again later (due again with
                // the remaking on: the card may have had no room).
                if remake && holding.looks == 0 {
                    SWEPT[2].fetch_add(1, Relaxed);
                }
                if remake {
                    due.push(index);
                }
                again.push((index, Holding { looks: holding.looks + 1, ..holding }));
                continue;
            }
            // As a flip makes it ([`HostHeap::texture_slots_flip`]).
            if let Some(kept) = view.as_ref().and_then(|view| make(view, self.at(index))) {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "swept");
                self.put(index);
                self.quick_is(index, 0);
                self.made.set(index, key);
                self.zero_null_is(index, false);
                self.keep(index, kept);
                SWEPT[1].fetch_add(1, Relaxed);
            } else {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "swept, neutral");
                self.quick_is(index, 0);
                self.made.set(index, 0);
                self.zero_null_is(index, false);
                let kept = match &view {
                    Some(view) => neutral_for(view, self.at(index)),
                    None => {
                        null_view(self.at(index));
                        None
                    }
                };
                self.put(index);
                self.clear_twin(index);
                self.keep(index, kept);
                SWEPT[4].fetch_add(1, Relaxed);
            }
            due.push(index);
        }
        if !again.is_empty() {
            with_holding(|kept| {
                for (index, holding) in again {
                    kept.again(heap, index, holding, frame + frames);
                }
            });
        }
        for index in due {
            self.queue_texture(index, true, false, frame);
        }
        let took = began.elapsed().as_nanos() as u64;
        SWEEP_TIME[0].fetch_add(1, Relaxed);
        SWEEP_TIME[1].fetch_add(took, Relaxed);
        SWEEP_TIME[2].fetch_max(took, Relaxed);
        SWEEP_TIME[3].fetch_add(looked, Relaxed);
    }
}

/// Every 10 s while they change (`crate::shadow`'s lead lines): lost swaps
/// and what became of them, the slots showing another texture than their
/// view names now (found so at a look and not swapped since), and the
/// sweep's own time.
pub(crate) fn kept_line() {
    static LAST: Mutex<Option<(std::time::Instant, [u64; 7])>> = Mutex::new(None);
    let now = SWEPT.each_ref().map(|n| n.load(Relaxed));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let due = last.as_ref().is_none_or(|(at, _)| at.elapsed() >= std::time::Duration::from_secs(10));
    if !due || last.as_ref().is_some_and(|(_, was)| *was == now) || now.iter().all(|&n| n == 0) {
        return;
    }
    *last = Some((std::time::Instant::now(), now));
    drop(last);
    let (tracked, lost_now) = {
        let holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
        holding.as_ref().map_or((0, 0), |k| (k.by_slot.len(), k.lost_now()))
    };
    let (frames, remake) = kept_sweep();
    let runs = SWEEP_TIME[0].load(Relaxed).max(1) as f64;
    tracing::info!(
        "kept slots whose swap was lost (still showing the other texture {frames} frames on, VICTORY_KEPT_SWEEP: {}), since the start: {} \
         ({} made from the new view, {} whose new texture had no host copy yet, {} given the neutral texture); {} slots showing another \
         texture than their view names now, {} looks again at them, {} shown with their own texture at a later look; flips whose view the \
         host could not make: {}; {} slots kept showing another texture tracked; the sweep {:.1} us a frame (the longest {:.0} us), {:.1} \
         looked at a frame; left as they were for a host copy not safe to show yet (VICTORY_KEPT_SWEEP_SAFE: {}): {} made while lists \
         sent before it may still run, {} no upload had filled",
        if remake { "made again" } else { "counted only" },
        now[0],
        now[1],
        now[2],
        now[4],
        lost_now,
        now[5],
        now[6],
        now[3],
        tracked,
        SWEEP_TIME[1].load(Relaxed) as f64 / runs / 1e3,
        SWEEP_TIME[2].load(Relaxed) as f64 / 1e3,
        SWEEP_TIME[3].load(Relaxed) as f64 / runs,
        if sweep_safe() { "on" } else { "off" },
        HELD_BACK[0].load(Relaxed),
        HELD_BACK[1].load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_counts_only_unless_given_frames() {
        assert_eq!(sweep_asked(None), (120, false));
        assert_eq!(sweep_asked(Some("0")), (120, false));
        assert_eq!(sweep_asked(Some(" 60 ")), (60, true));
        assert_eq!(sweep_asked(Some("x")), (120, false));
    }

    /// The sweep of a frame takes only the slots whose time has come, of
    /// its own heap, each slot once for its record; one held anew for
    /// another record waits for its own time.
    #[test]
    fn kept_slots_come_due_in_order_and_once() {
        let mut k = Holdings::default();
        k.hold(1, 10, 0x100, 7, 0, 120);
        k.hold(1, 10, 0x100, 7, 5, 120); // The same record again: as it was.
        k.hold(2, 11, 0x200, 8, 1, 120); // Another heap.
        k.hold(1, 12, 0x300, 9, 2, 120);
        assert_eq!(k.due(1, 119), (vec![], 0));
        let (due, looked) = k.due(1, 120);
        assert_eq!(looked, 1);
        assert_eq!(due.iter().map(|(i, h)| (*i, h.key, h.since)).collect::<Vec<_>>(), vec![(10, 7, 0)]);
        // Slot 12 held anew for another record before its time.
        k.hold(1, 12, 0x300, 10, 50, 120);
        let (due, _) = k.due(1, 122);
        assert!(due.is_empty());
        assert_eq!(k.due(1, 170).0.iter().map(|(i, h)| (*i, h.key)).collect::<Vec<_>>(), vec![(12, 10)]);
        // The other heap's is still there, at the front.
        assert_eq!(k.order.front().map(|o| o.1), Some(2));
        assert_eq!(k.due(2, 200).0.len(), 1);
        assert!(k.by_slot.is_empty() && k.order.is_empty());
    }

    /// A slot looked at again is due later and counts among those showing
    /// another texture now; why its flip was let go stays with it.
    #[test]
    fn a_lost_slot_is_looked_at_again() {
        let mut k = Holdings::default();
        k.hold(1, 3, 0x100, 7, 0, 10);
        k.lost(1, 3, 7, "its record was written again or went");
        k.lost(1, 3, 8, "another record's");
        let (mut due, _) = k.due(1, 10);
        let (index, holding) = due.pop().unwrap();
        assert_eq!(holding.why, "its record was written again or went");
        assert_eq!(k.lost_now(), 0);
        k.again(1, index, Holding { looks: 1, ..holding }, 20);
        assert_eq!(k.lost_now(), 1);
        assert!(k.due(1, 19).0.is_empty());
        assert_eq!(k.due(1, 20).0[0].1.looks, 1);
    }
}
