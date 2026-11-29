//! A texture whose view is written into a slot again in a later frame while
//! it has no host copy is given one then (`VICTORY_WAITING_AGAIN=1`; off by
//! default; A/B-able).
//!
//! A slot written with a view of a texture that has no host copy waits for
//! one ([`super::wait_for`]): the copy is made when the texture is first used
//! through a table, or when more than 64 slots wait for it. A texture that
//! shaders pick only by index from the heap never is, and its slots stay null
//! (black) for as long as no draw names it otherwise: objects whose textures
//! only an index names popped in and out. The title writes such a slot again
//! frame after frame; written once (as the title does for every texture's
//! views when it makes it, and copies them about later) is no sign of use.
//!
//! Only textures the title fills (`crate::resource::title_fills`): render
//! targets and textures the host writes stay as they are, waiting for the
//! first command that writes them. Made with them, another line's card held
//! 1,170 target copies of 4,297 MB against 734 of 2,618 MB without, at 93-94 %
//! of its budget (its 86f8a94 and 68f1e63, which left them out). What the
//! title-filled ones cost here is counted ([`line`]): every copy is card
//! memory, and the card's memory is private commit on this driver.
//!
//! From another line's e3444a6 and 15c3179.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether such textures are made (`VICTORY_WAITING_AGAIN=1`).
pub(super) fn waiting_again() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_WAITING_AGAIN") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAITING_AGAIN").is_some_and(|v| v == "1"))
}

/// The waiting slots, by their handle: the texture they were written with
/// and the frame they were last written in. Only with the switch on.
static WRITTEN: std::sync::LazyLock<Mutex<HashMap<u64, (usize, u64)>>> = std::sync::LazyLock::new(Mutex::default);

/// More slots than this, and the map starts anew (some 3 MB): a slot left in
/// it is one whose texture was made otherwise, or written with another view.
const MOST: usize = 1 << 16;

/// Since the start: textures made as their view was written again, the bytes
/// the card gives their copies, the microseconds the making took; and
/// textures left waiting as the title does not fill them.
pub(super) static AGAIN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Slot `handle` was written with a view of texture `resource` in `frame`:
/// whether it was written with it in an earlier frame already. (Another slot
/// written earlier does not count.)
fn note_waiting(written: &mut HashMap<u64, (usize, u64)>, handle: u64, resource: usize, frame: u64) -> bool {
    match written.insert(handle, (resource, frame)) {
        Some((was, at)) => was == resource && at < frame,
        None => false,
    }
}

/// Whether slot `handle`, written with a view of texture `resource` that
/// has no host copy, makes that copy now (above). `fills`: the title fills
/// the texture.
pub(super) fn written_again(resource: usize, handle: u64, fills: impl FnOnce() -> bool) -> bool {
    if !waiting_again() {
        return false;
    }
    let frame = crate::frame::current();
    let again = {
        let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if written.len() >= MOST {
            written.clear();
        }
        note_waiting(&mut written, handle, resource, frame)
    };
    if !again {
        return false;
    }
    if !fills() {
        AGAIN[3].fetch_add(1, Relaxed);
        return false;
    }
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    true
}

/// A texture so made: its card bytes (0: not made), since `began`.
pub(super) fn made(bytes: Option<u64>, began: std::time::Instant) {
    AGAIN[0].fetch_add(u64::from(bytes.is_some()), Relaxed);
    AGAIN[1].fetch_add(bytes.unwrap_or(0), Relaxed);
    AGAIN[2].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
}

/// The line for the 5 s lines: what the switch made, while it is on or made
/// any.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn line() -> Option<String> {
    let [made, bytes, us, left] = AGAIN.each_ref().map(|n| n.load(Relaxed));
    if !waiting_again() && made == 0 {
        return None;
    }
    Some(format!(
        "textures given their host copy as their view was written into a slot again while they had none (VICTORY_WAITING_AGAIN={}), \
         since the start: {made}, {} MB on the card (all of it commit), {:.1} ms making them; {left} left waiting as the title does not \
         fill them (targets)",
        u8::from(waiting_again()),
        bytes >> 20,
        us as f64 / 1e3
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written again in a later frame counts; in the same frame, with another
    /// texture, or another slot written earlier does not.
    #[test]
    fn a_slot_written_again_in_a_later_frame_counts() {
        let mut written = HashMap::new();
        assert!(!note_waiting(&mut written, 0x100, 7, 10), "first time");
        assert!(!note_waiting(&mut written, 0x100, 7, 10), "same frame");
        assert!(note_waiting(&mut written, 0x100, 7, 11), "a later frame");
        assert!(!note_waiting(&mut written, 0x200, 7, 12), "another slot");
        assert!(!note_waiting(&mut written, 0x100, 8, 13), "another texture");
        assert!(note_waiting(&mut written, 0x100, 8, 14));
    }

    /// Off by default: nothing is made.
    #[test]
    fn off_unless_set() {
        if std::env::var_os("VICTORY_WAITING_AGAIN").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!written_again(1, 2, || true));
        }
    }
}
