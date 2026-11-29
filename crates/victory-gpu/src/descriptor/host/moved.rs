//! A slot that shows a texture and is written with a view of another texture
//! of the same description elsewhere ([`Kin::Moved`]) goes on showing the old
//! host copy until the new one is made (`VICTORY_KEEP_SHOWN`): a title that
//! moves a texture in its memory writes its view again at the new place. But
//! "the same description" is also another texture of the same size and
//! format, and then the slot shows that one's bytes until the new copy comes
//! (our own census, `same_bytes`: 194 such slots in a run of 15 minutes
//! showed another texture's bytes, 80,455 could not be told).
//!
//! With `VICTORY_KEEP_MOVED=1` (off by default; A/B-able) such a slot keeps
//! the old copy only when both of these say it is the same texture:
//! - sampled bytes of the two places are alike ([`same_content`]: sixteen
//!   pieces of 4 KiB spread over the texture, its small levels among them;
//!   not if a piece cannot be read, nor if all read is zeros);
//! - the new place holds the very bytes the copy the slot shows was last
//!   filled from ([`held_at`], by the same digest the upload took).
//!
//! Otherwise it is not kept, and shows what a slot that is not kept shows:
//! null while the new texture waits (or the stand-in, `VICTORY_WAIT_STANDIN`),
//! the neutral texture where the new view is shown after its upload. The
//! answer is remembered for the slot and the two records, so that every draw
//! that reads the slot while it waits does not read memory again: a refusal
//! for [`REFUSED_MS`] (the new place may be filled by then), a keep for as
//! long as the copy holds what it held when it was kept.
//!
//! From another line's `keep_safely` (its 9aa32fe, 7753ead, 3e76210 and
//! 822ef9f), without its watch of kept slots at every texture pass: a kept
//! slot whose copy changes under it is told so here only when it is asked
//! again, and the lost-swap sweep (`VICTORY_KEPT_SWEEP`) ends the rest.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::{HostHeap, View};
use crate::texture::Digest;

/// Whether the check is made (`VICTORY_KEEP_MOVED=1`; off: a slot keeps a
/// texture of the same description with no look at its bytes, as before).
pub(super) fn keep_moved() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_KEEP_MOVED") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_MOVED").is_some_and(|v| v == "1"))
}

/// Since the start, the slots asked about with the switch on: kept; refused
/// as sampled bytes of the two places differ, as a piece could not be read
/// or all were zeros, as the new place holds other bytes than the copy was
/// filled from, as nothing could be read there or only zeros, as it is not
/// known what the copy holds (the slot shows an older copy than the
/// texture's, or one no digest tells); and kept slots asked again whose copy
/// had changed since.
pub(super) static MOVED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// How long a refusal stands before the slot is asked about again (ms).
const REFUSED_MS: u64 = 250;

/// So many pieces of so many bytes are compared by [`same_content`].
const SAME_PIECES: u64 = 16;
const SAME_PIECE: u64 = 4096;

/// What title memory at another place holds against a host copy
/// ([`held_at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum There {
    /// The very bytes the copy was last filled from.
    Same,
    /// Other bytes.
    Other,
    /// Nothing of it could be read.
    Unreadable,
    /// Only zeros: nothing was put there yet.
    Zeros,
    /// What the copy was filled from is not known.
    Unknown,
}

/// What a copy holds, as its last upload said: shared with the copy, and
/// what it said when the slot was kept.
type Held = (Arc<crate::resource::Holds>, Option<(u32, Digest)>);

/// A slot asked about: the record it shows and the one the title wrote,
/// whether it was kept, when it was answered (ms), and the copy it shows.
struct Memo {
    shown: u64,
    new: u64,
    kept: bool,
    at: u64,
    copy: Option<Held>,
}

impl Memo {
    /// Whether the copy it shows still holds what it held when kept.
    fn intact(&self) -> bool {
        self.copy.as_ref().is_none_or(|(holds, held)| *holds.lock().unwrap_or_else(|e| e.into_inner()) == *held)
    }
}

/// The answers, by heap (its address) and slot.
static MEMO: std::sync::LazyLock<Mutex<HashMap<(usize, u32), Memo>>> = std::sync::LazyLock::new(Mutex::default);

/// More answers than this, and the old ones go: one asked again is read again.
const MEMO_MOST: usize = 1 << 16;

/// Whether `bytes` of title memory at `a` and at `b` hold the same texture,
/// by [`SAME_PIECES`] pieces read through `read` (title memory may be away):
/// `None` if a piece cannot be read, or every piece read is zeros (memory
/// nothing was put in yet says nothing).
fn same_content(read: impl Fn(u64, &mut [u8]) -> bool, a: u64, b: u64, bytes: u64) -> Option<bool> {
    if bytes == 0 {
        return None;
    }
    let spots: Vec<(u64, u64)> = if bytes <= SAME_PIECE * SAME_PIECES {
        vec![(0, bytes)]
    } else {
        (0..SAME_PIECES).map(|i| (((bytes - SAME_PIECE) * i / (SAME_PIECES - 1)) & !3, SAME_PIECE)).collect()
    };
    let (mut x, mut y) = (Vec::new(), Vec::new());
    let mut any = false;
    for (at, len) in spots {
        x.resize(len as usize, 0);
        y.resize(len as usize, 0);
        if !read(a + at, &mut x) || !read(b + at, &mut y) {
            return None;
        }
        if x != y {
            return Some(false);
        }
        any |= x.iter().any(|&v| v != 0);
    }
    any.then_some(true)
}

/// [`held_at`] once `got` bytes of `read` were there.
fn held_there(got: usize, read: &[u8], held: Digest) -> There {
    if got == 0 {
        There::Unreadable
    } else if crate::texture::digest(read) == held {
        There::Same
    } else if read.iter().all(|&b| b == 0) {
        There::Zeros
    } else {
        There::Other
    }
}

/// Whether the texture `resource`, placed at `address` instead, holds what
/// its host copy `copy` was last filled from: the levels it was filled from
/// on, read as the upload read them (from the start of the texture's memory)
/// and told by the same digest.
fn held_at(resource: crate::object::This, copy: &crate::resource::HostTexture, address: u64) -> There {
    let Some((from, held)) = *copy.holds.lock().unwrap_or_else(|e| e.into_inner()) else {
        return There::Unknown;
    };
    let Some((_, desc)) = crate::resource::texture_memory(resource) else {
        return There::Unknown;
    };
    let Some(layout) = crate::resource::texture_layout(&desc) else {
        return There::Unknown;
    };
    let size = layout.planes[0].layout.bytes_from(from) as usize;
    if size == 0 {
        return There::Unknown;
    }
    let mut read = vec![0u8; size];
    let got = crate::host::read_there(address as *const u8, &mut read);
    held_there(got, &read, held)
}

/// The address of a view of memory the title placed a texture in.
fn placed_address(desc: &[u32; 16]) -> u64 {
    u64::from(desc[10]) | u64::from(desc[11]) << 32
}

/// Where in [`MOVED`] a refusal is counted: by the sampled places (`alike`)
/// and what the new place holds of the copy.
fn refused_as(alike: Option<bool>, there: There) -> usize {
    match (alike, there) {
        (Some(false), _) => 1,
        (None, _) => 2,
        (_, There::Other) => 3,
        (_, There::Unreadable | There::Zeros) => 4,
        (_, There::Unknown) => 5,
        (Some(true), There::Same) => 0,
    }
}

impl HostHeap {
    /// Whether slot `index`, showing the view of record `shown` (`old`) and
    /// written with that of record `new` (`view`), of a texture of the same
    /// description elsewhere ([`super::Kin::Moved`]), may go on showing the
    /// old copy: always without the switch; with it only as the module says.
    /// Under the slot's lock.
    pub(super) fn moved_kept(&self, index: u32, (shown, old): (u64, &View), (new, view): (u64, &View)) -> bool {
        if !keep_moved() {
            return true;
        }
        let own = std::ptr::from_ref(self) as usize;
        let now = crate::host::now_ms();
        {
            let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = memo.get(&(own, index)).filter(|m| m.shown == shown && m.new == new) {
                if m.kept {
                    let intact = m.intact();
                    if !intact {
                        MOVED[6].fetch_add(1, Relaxed);
                        memo.remove(&(own, index));
                    }
                    return intact;
                }
                if now.saturating_sub(m.at) < REFUSED_MS {
                    return false;
                }
            }
        }
        let (View::Placed(false, resource, from), View::Placed(false, _, to)) = (old, view) else {
            return false;
        };
        let (a, b) = (placed_address(from), placed_address(to));
        // The copy the slot shows, if it is its texture's copy now: what it
        // was filled from is known then.
        let shows = self.kept.get(index as usize).and_then(|k| {
            k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(windows::core::Interface::as_raw)
        });
        let texture = crate::resource::texture_at_made(a, resource);
        let current = texture.zip(shows).and_then(|(texture, shows)| {
            crate::resource::made_copy(texture)
                .filter(|c| windows::core::Interface::as_raw(&c.texture) == shows)
                .map(|c| (texture, c))
        });
        let read = |at: u64, into: &mut [u8]| crate::host::read_into(at as *const u8, into);
        let alike = crate::resource::placed_bytes(resource).and_then(|bytes| same_content(read, a, b, bytes));
        let there = match (&current, alike) {
            (Some((texture, copy)), Some(true)) => {
                // (Where the upload read from, at the new place.)
                let start = crate::resource::texture_memory(*texture).map_or(a, |(memory, _)| memory as u64);
                held_at(*texture, copy, b + start.saturating_sub(a))
            }
            _ => There::Unknown,
        };
        let kept = alike == Some(true) && there == There::Same;
        MOVED[if kept { 0 } else { refused_as(alike, there) }].fetch_add(1, Relaxed);
        let copy = current.filter(|_| kept).map(|(_, c)| {
            let held = *c.holds.lock().unwrap_or_else(|e| e.into_inner());
            (c.holds.clone(), held)
        });
        let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
        if memo.len() >= MEMO_MOST {
            memo.retain(|_, m| now.saturating_sub(m.at) < 2 * REFUSED_MS);
            if memo.len() >= MEMO_MOST {
                memo.clear();
            }
        }
        memo.insert((own, index), Memo { shown, new, kept, at: now, copy });
        kept
    }
}

/// The counts for the census of slots that showed another texture
/// (`same_bytes`): whether the switch is on, kept, refused in all, and the
/// refusals by why.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) fn counts() -> (bool, u64, u64, [u64; 5]) {
    let n = MOVED.each_ref().map(|n| n.load(Relaxed));
    let why = [n[1], n[2], n[3], n[4], n[5]];
    (keep_moved(), n[0], why.iter().sum::<u64>() + n[6], why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(pieces: &[(u64, Vec<u8>)]) -> impl Fn(u64, &mut [u8]) -> bool + '_ {
        move |at, into| {
            for (start, bytes) in pieces {
                if at >= *start && at + into.len() as u64 <= start + bytes.len() as u64 {
                    let from = (at - start) as usize;
                    into.copy_from_slice(&bytes[from..from + into.len()]);
                    return true;
                }
            }
            false
        }
    }

    /// Two places are the same texture only when every sampled piece is
    /// alike and something was put there; a piece that cannot be read says
    /// nothing.
    #[test]
    fn two_places_are_told_apart_by_sampled_pieces() {
        let bytes = 256 << 10;
        let texture: Vec<u8> = (0..bytes as u32).map(|i| (i % 251) as u8).collect();
        let mut other = texture.clone();
        // In the last piece: the small levels.
        other[bytes as usize - 10] ^= 1;
        let a = 0x1000_0000;
        let b = 0x2000_0000;
        let same = [(a, texture.clone()), (b, texture.clone())];
        assert_eq!(same_content(memory(&same), a, b, bytes), Some(true));
        let unlike = [(a, texture.clone()), (b, other)];
        assert_eq!(same_content(memory(&unlike), a, b, bytes), Some(false));
        let zeros = [(a, vec![0; bytes as usize]), (b, vec![0; bytes as usize])];
        assert_eq!(same_content(memory(&zeros), a, b, bytes), None);
        let away = [(a, texture.clone())];
        assert_eq!(same_content(memory(&away), a, b, bytes), None);
        // A small texture is compared whole.
        let small = [(a, texture[..1000].to_vec()), (b, texture[..1000].to_vec())];
        assert_eq!(same_content(memory(&small), a, b, 1000), Some(true));
        assert_eq!(same_content(memory(&small), a, b, 0), None);
    }

    /// The new place is told by the digest of what the copy was filled from.
    #[test]
    fn another_place_is_told_by_the_digest_of_what_the_copy_holds() {
        let texture: Vec<u8> = (0..4096u32).map(|i| (i % 253) as u8).collect();
        let held = crate::texture::digest(&texture);
        assert_eq!(held_there(texture.len(), &texture, held), There::Same);
        let mut other = texture.clone();
        other[4000] ^= 1;
        assert_eq!(held_there(other.len(), &other, held), There::Other);
        let zeros = vec![0u8; texture.len()];
        assert_eq!(held_there(zeros.len(), &zeros, held), There::Zeros);
        assert_eq!(held_there(0, &zeros, held), There::Unreadable);
    }

    /// A slot is kept only when both tests say so; a refusal is counted by
    /// the first that said no.
    #[test]
    fn refusals_are_counted_by_why() {
        assert_eq!(refused_as(Some(true), There::Same), 0);
        assert_eq!(refused_as(Some(false), There::Same), 1);
        assert_eq!(refused_as(None, There::Unknown), 2);
        assert_eq!(refused_as(Some(true), There::Other), 3);
        assert_eq!(refused_as(Some(true), There::Zeros), 4);
        assert_eq!(refused_as(Some(true), There::Unreadable), 4);
        assert_eq!(refused_as(Some(true), There::Unknown), 5);
    }

    /// A kept answer stands while the copy holds what it held when kept.
    #[test]
    fn a_kept_slot_stands_while_its_copy_is_as_it_was() {
        let held = Some((0, crate::texture::digest(b"one")));
        let holds: Arc<crate::resource::Holds> = Arc::new(Mutex::new(held));
        let memo = Memo { shown: 1, new: 2, kept: true, at: 0, copy: Some((holds.clone(), held)) };
        assert!(memo.intact());
        *holds.lock().unwrap() = Some((0, crate::texture::digest(b"two")));
        assert!(!memo.intact());
        assert!(Memo { shown: 1, new: 2, kept: true, at: 0, copy: None }.intact());
    }

    /// Off by default: every such slot is kept as before.
    #[test]
    fn off_unless_set() {
        if std::env::var_os("VICTORY_KEEP_MOVED").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!keep_moved());
        }
    }
}
