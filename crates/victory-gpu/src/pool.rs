//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Bytes of a block unless `VICTORY_TEXTURE_BLOCK_MB` / `VICTORY_STAGING_BLOCK_MB`
/// say less ([`Pool::block`]); pieces of more than half of one are not pooled
/// (with blocks made ahead, [`ahead`]: of more than one). Every count of
/// blocks below ([`SPARE`], [`SPARE_KEPT`], [`STAGING_KEPT`], [`SPARES`],
/// [`ahead`], [`spares_by_commit`]) counts blocks of this size: with smaller
/// blocks a pool keeps as many bytes, in more blocks ([`Pool::blocks_of`]).
const BLOCK: u64 = 64 << 20;
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them.
const STAGING_KEPT: usize = 8;
/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// The size of new blocks from `name` (MiB, 4 to 64; 64 otherwise), read once
/// by the caller.
fn block_from(name: &str) -> u64 {
    let mb = std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
    match mb {
        Some(mb @ 4..=64) => mb << 20,
        Some(mb) => {
            tracing::warn!("{name}={mb} is not 4 to 64: blocks of 64 MiB");
            BLOCK
        }
        None => BLOCK,
    }
}

/// Bytes of a block of textures (`VICTORY_TEXTURE_BLOCK_MB`, 64 by default).
///
/// Why smaller: a block's memory comes back only once every piece of it is
/// back, and a 64 MiB block holds about 530 of the title's textures, any one
/// of which a slot shows keeps it (report 12 of 2026-11-28: 0.8-1.5 GB free
/// inside 6.1-6.4 GB of blocks; 2.5-3.0 GB in a longer run). Textures bigger
/// than a block are each an allocation of their own ([`texture`]).
fn texture_block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| block_from("VICTORY_TEXTURE_BLOCK_MB"))
}

/// Bytes of a block of staging buffers (`VICTORY_STAGING_BLOCK_MB`, 64 by
/// default): 640-704 MB of them held 50-110 MB of staging for whole sessions.
fn staging_block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| block_from("VICTORY_STAGING_BLOCK_MB"))
}

/// Whether a pool places a piece in the fullest block it fits in
/// (`VICTORY_TEXTURE_PLACE=fullest`, `VICTORY_STAGING_PLACE=fullest`) rather
/// than in the first by number: blocks that empty stay emptying, and go.
fn fullest_from(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim().eq_ignore_ascii_case("fullest"))
}

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below 85 % ([`crate::host::keep_freed`]), else [`SPARE`];
/// and no more than the commit left allows ([`spares_by_commit`]).
/// Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    let by_commit = commit_reserve().map_or(usize::MAX, |reserve| {
        // (The count of empty blocks from the last look if the pool is busy.)
        // (Bytes of them, as the blocks may be smaller than [`BLOCK`].)
        let held = match TEXTURES.try_lock() {
            Ok(pool) => {
                let empty = pool.empty_bytes();
                SPARE_RULES[2].store(empty as usize, Ordering::Relaxed);
                empty
            }
            Err(_) => SPARE_RULES[2].load(Ordering::Relaxed) as u64,
        };
        crate::residency::commit_left().map_or(usize::MAX, |left| {
            // The same judgement of "short" as the empty blocks get: what
            // would be left were they let go is under the reserve.
            COMMIT_SHORT.store(left.saturating_add(held) < reserve, Ordering::Relaxed);
            spares_by_commit(left, held, reserve)
        })
    });
    SPARE_RULES[1].store(by_commit, Ordering::Relaxed);
    if !crate::residency::on() {
        let by_card = spares(memory, crate::host::keep_freed());
        SPARE_RULES[0].store(by_card, Ordering::Relaxed);
        let limit = by_card.min(by_commit);
        let was = SPARES.swap(limit, Ordering::Relaxed);
        // Fewer for want of commit: let go now, not at the pool's next
        // allocation, which may be seconds away while commit is short.
        if limit < was
            && by_commit < by_card
            && let Ok(mut pool) = TEXTURES.try_lock()
        {
            pool.reclaim(now(), limit, true);
        }
        return;
    }
    // (`VICTORY_RESIDENCY=1`, codec-d/cool_fox c64fc9b4/e94d277a: fewer
    // spares while the system is short of memory, and idle blocks let go now,
    // not at the pool's next allocation.)
    let pressure = crate::residency::pressured();
    let by_card = spares(memory, crate::host::keep_freed() && !pressure);
    SPARE_RULES[0].store(by_card, Ordering::Relaxed);
    let limit = by_card.min(by_commit);
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    if let Ok(mut pool) = TEXTURES.try_lock() {
        pool.reclaim(tick, limit, true);
    }
    if let Ok(mut pool) = STAGING.try_lock() {
        let staging_limit = if crate::residency::critical_commit() {
            0
        } else if pressure {
            1
        } else {
            limit
        };
        pool.reclaim(tick, staging_limit, true);
    }
}

/// Lets go of every empty block now, of textures and of staging, whatever
/// the rules keep (`crate::host::shed_idle`: an allocation was refused).
/// The bytes of them. A pool held by another thread is left.
pub(crate) fn shed() -> u64 {
    let tick = now();
    let mut freed = 0;
    if let Ok(mut pool) = TEXTURES.try_lock() {
        let before = pool.empty_bytes();
        pool.reclaim(tick, 0, true);
        freed += before.saturating_sub(pool.empty_bytes());
    }
    if let Ok(mut pool) = STAGING.try_lock() {
        let before = pool.empty_bytes();
        pool.reclaim(tick, 0, true);
        freed += before.saturating_sub(pool.empty_bytes());
    }
    freed
}

fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, ..]) if keep && u128::from(used) * 100 < u128::from(budget) * 85 => SPARE_KEPT,
        _ => SPARE,
    }
}

/// The commit the texture pool's empty blocks must leave to everything else
/// (`VICTORY_SPARE_COMMIT_MB`, MiB, 2048 by default; 0: none, the card's rule
/// alone, as before).
///
/// Why: on this PC (16 GB card, 32 GB of RAM) each MB of the card's memory
/// is a MB of the system's commit too (measured), and the process lives
/// within 0.3 to 1.5 GB of the commit limit for whole sessions (it died of
/// 0x8007000E with 717 MB left). The card's rule alone kept up to 64 empty
/// blocks, 4 GiB, while the card was under 85 % full: as it was at 81 % with
/// 1.0 GB left to commit (after the eviction change of beloooo). 2 GiB:
/// above the 0.3-1.5 GB the sessions run at, so in play the pool keeps
/// [`SPARE`] whatever the card has; at the start (8 to 28 GB left) it keeps
/// what the card's rule says.
fn commit_reserve() -> Option<u64> {
    static RESERVE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *RESERVE.get_or_init(|| {
        let mb = std::env::var("VICTORY_SPARE_COMMIT_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(2048);
        (mb > 0).then_some(mb << 20)
    })
}

/// The most empty blocks kept with `left` bytes left to commit, `held` of
/// them in the empty blocks there are now, and `reserve` to leave: as many
/// as would leave `reserve` were the others let go (`held` counts in: a block
/// let go gives its bytes back to what is left, and the count does not then
/// grow again the next second), [`SPARE`] at least, as the card's rule.
fn spares_by_commit(left: u64, held: u64, reserve: u64) -> usize {
    (left.saturating_add(held).saturating_sub(reserve) / BLOCK).max(SPARE as u64).try_into().unwrap_or(usize::MAX)
}

/// For the log: the most empty blocks kept by the card's rule and by the
/// commit left (`usize::MAX`: no limit), and the bytes of the empty blocks at
/// the last look ([`room`]).
static SPARE_RULES: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// Whether commit was short at the last look ([`room`], once a second): what
/// is left to commit, with the empty blocks of textures let go, is under
/// [`commit_reserve`]. (What is left swings as the page file grows; this is
/// the judgement the empty blocks already get.)
static COMMIT_SHORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether commit was short at the last look ([`COMMIT_SHORT`], once a
/// second from [`room`]): for what else is kept idle on the PC's memory
/// (`crate::host`'s scratch chunks).
pub(crate) fn commit_short() -> bool {
    COMMIT_SHORT.load(Ordering::Relaxed)
}

/// `VICTORY_TEXTURE_ROOM_COMMIT=1`: while commit is short ([`COMMIT_SHORT`]),
/// the free room inside the blocks of textures counts as the card's memory in
/// use to the sweep's line (`crate::resource::let_go_idle`), but for the
/// empty blocks kept on purpose ([`SPARES`]). Off: all of it is taken off
/// what the card has in use, as before, and the card can stand at its line
/// plus the holes for good (report 12 of 2026-11-28: 2.5-3.0 GB of them).
fn room_commit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_ROOM_COMMIT").is_some_and(|v| v == "1"))
}

/// Looks of the sweep that counted the room as used, and the bytes it
/// counted at the last ([`sweep_room`]).
static ROOM_COUNTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What the sweep takes off the card's use as room for new textures:
/// [`texture_room`], or with [`room_commit`] while commit is short no more
/// than the empty blocks kept on purpose.
pub(crate) fn sweep_room() -> u64 {
    let room = texture_room();
    sweep_room_of(room, room_commit() && COMMIT_SHORT.load(Ordering::Relaxed), SPARES.load(Ordering::Relaxed))
}

fn sweep_room_of(room: u64, short: bool, spares: usize) -> u64 {
    if !short {
        return room;
    }
    let kept = room.min((spares as u64).saturating_mul(BLOCK));
    ROOM_COUNTED[0].fetch_add(1, Ordering::Relaxed);
    ROOM_COUNTED[1].store(room - kept, Ordering::Relaxed);
    kept
}

/// For the log: the empty blocks of textures kept at most now, by the card's
/// rule, and by the commit left (`None`: no limit by it).
#[cfg(feature = "diagnostics")]
pub(crate) fn spare_rules() -> (usize, usize, Option<usize>) {
    let by_commit = SPARE_RULES[1].load(Ordering::Relaxed);
    (SPARES.load(Ordering::Relaxed), SPARE_RULES[0].load(Ordering::Relaxed), (by_commit != usize::MAX).then_some(by_commit))
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before). Counted in blocks
/// of [`BLOCK`]: with smaller blocks as many bytes are made ahead, in more
/// of them ([`Pool::take_ripe`]).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed)) }
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch.
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]))
    }

    /// The lowest place for `len` bytes at a multiple of `align`: the free
    /// range it lies in and where.
    fn find(&self, len: u64, align: u64) -> Option<(u64, u64, u64)> {
        self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })
    }

    /// The lowest place for `len` bytes at a multiple of `align`, taken.
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.find(len, align)?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    fn give(&mut self, mut start: u64, mut len: u64) {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// Bytes of the pieces taken from it and not yet back in `free` (those
    /// resting count): the block's size less what `free` has.
    held: u64,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
}

struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back, and when each may be used again.
    resting: VecDeque<(u64, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    /// No new block is asked for before this time after one was refused
    /// ([`Pool::grow`]).
    retry_growth_at: u64,
    /// Bytes of each of its blocks.
    block: u64,
    /// Pieces go to the fullest block they fit in ([`fullest_from`]).
    fullest: bool,
    /// Blocks let go since the start, and pieces cut from blocks that were
    /// not ripe ([`Ripe`]).
    freed: u64,
    unripe: u64,
}

/// Of the blocks `ok` lets in, the one with the most bytes held in which
/// `len` bytes at a multiple of `align` fit (of those as full, the lowest
/// number). One pass, no allocation: a block is looked into only if it has
/// `len` free and holds more than the best found so far.
fn fullest_fit<B>(blocks: &[Option<Block<B>>], size: u64, len: u64, align: u64, ok: impl Fn(&Block<B>) -> bool) -> Option<usize> {
    let mut best: Option<(u64, usize)> = None;
    for (i, b) in blocks.iter().enumerate() {
        let Some(b) = b else { continue };
        if size.saturating_sub(b.held) < len || best.is_some_and(|(held, _)| b.held <= held) || !ok(b) {
            continue;
        }
        if b.free.find(len, align).is_some() {
            best = Some((b.held, i));
        }
    }
    best.map(|(_, i)| i)
}

/// How many blocks of `block` bytes hold as much as `units` blocks of
/// [`BLOCK`] (at least as much).
fn blocks_of(units: usize, block: u64) -> usize {
    (units as u64).saturating_mul(BLOCK).div_ceil(block).try_into().unwrap_or(usize::MAX)
}

impl<B: Clone> Pool<B> {
    /// At most `most` empty blocks' worth of [`BLOCK`] kept, in blocks of
    /// `block` bytes.
    const fn new(most: usize, block: u64, fullest: bool) -> Pool<B> {
        Pool {
            blocks: Vec::new(),
            resting: VecDeque::new(),
            spare: 0,
            most,
            retry_growth_at: 0,
            block,
            fullest,
            freed: 0,
            unripe: 0,
        }
    }

    /// [`blocks_of`] this pool's blocks.
    fn blocks_of(&self, units: usize) -> usize {
        blocks_of(units, self.block)
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty.
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        if len == 0 || len > self.largest(ripe) {
            return None;
        }
        self.rested(now);
        let mut found = None;
        if self.fullest {
            if let Some(i) = fullest_fit(&self.blocks, self.block, len, align, |b| ripe.is(b)) {
                found = self.blocks[i].as_mut().and_then(|b| b.free.take(len, align)).map(|start| (i, start));
            }
        } else {
            for (i, block) in self.blocks.iter_mut().enumerate() {
                if let Some(block) = block
                    && ripe.is(block)
                    && let Some(start) = block.free.take(len, align)
                {
                    found = Some((i, start));
                    break;
                }
            }
        }
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        let (i, start) = match found {
            Some(found) => found,
            None => {
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                self.unripe += 1;
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            // As many bytes ahead whatever the blocks' size ([`blocks_of`]),
            // made as fast: up to a [`BLOCK`]'s worth for each piece cut, one
            // block when they are of that size, as before. (The block the
            // piece was just cut from is no empty one any more.)
            let ahead = self.blocks_of(ripe.ahead);
            let mut empty = self.empty();
            let mut made = 0;
            while empty < ahead
                && made < self.blocks_of(1)
                && let Some(memory) = self.grow(now, &mut make)
            {
                self.add(memory, ripe.started);
                empty += 1;
                made += 1;
            }
        }
        let block = self.blocks[i].as_mut()?;
        block.held += len;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    /// A new block from `make`, unless one was refused less than 500 ms ago
    /// (codec-d/cool_fox 08e4574d: a refused 64 MiB block is not asked for
    /// again for each small texture; the blocks there are still used).
    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if now < self.retry_growth_at {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.retry_growth_at = now.saturating_add(500);
        }
        block
    }

    /// The largest piece cut from a block: half of one, a whole one with
    /// blocks made ahead.
    fn largest(&self, ripe: Ripe) -> u64 {
        if ripe.ahead > 0 { self.block } else { self.block / 2 }
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] =
            Some(Block { memory, free: Ranges::new(self.block), held: 0, used_to: 0, made, since: crate::host::now_ms() });
        i
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.resting.push_back((now + REST, piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        self.reclaim(now, SPARES.load(Ordering::Relaxed), false);
    }

    /// [`Pool::rested`] with at most `limit` empty blocks kept; `sweep`: the
    /// empty blocks are looked at even if no piece came back.
    fn reclaim(&mut self, now: u64, limit: usize, sweep: bool) {
        let mut any = false;
        while let Some(&(ready, piece)) = self.resting.front()
            && ready <= now
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                block.held = block.held.saturating_sub(piece.len);
                any |= block.free.whole(self.block);
            }
        }
        // (Without a piece given back too, once there is less room.) In
        // blocks of this pool's size: as many bytes as `limit` of [`BLOCK`].
        let most = self.blocks_of(limit.min(self.most));
        if sweep || any || most < self.spare {
            self.spare = most;
            let mut spare = 0;
            let size = self.block;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(size)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                        self.freed += 1;
                    }
                }
            }
        }
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// Blocks with nothing in them.
    fn empty(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.free.whole(self.block)).count()
    }

    /// Their bytes.
    fn empty_bytes(&self) -> u64 {
        self.empty() as u64 * self.block
    }

    /// Bytes of all its blocks.
    fn bytes(&self) -> u64 {
        self.blocks() as u64 * self.block
    }

    /// For the memory line ([`census`]).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    fn census(&self) -> Census {
        let mut c = Census { block: self.block, fullest: self.fullest, freed: self.freed, unripe: self.unripe, ..Census::default() };
        for b in self.blocks.iter().flatten() {
            c.blocks += 1;
            c.free += self.block - b.held.min(self.block);
            c.empty += usize::from(b.free.whole(self.block));
            // Under 25 % held, 25 to 75 %, over 75 %.
            let share = b.held * 4;
            c.by_use[if share < self.block { 0 } else if share <= 3 * self.block { 1 } else { 2 }] += 1;
        }
        c.resting = self.resting.iter().map(|(_, p)| p.len).sum();
        c
    }
}

/// A pool's blocks, for the memory line.
#[derive(Default, Clone, Copy)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) struct Census {
    /// Bytes of a block, how many there are, how many are empty.
    pub block: u64,
    pub blocks: usize,
    pub empty: usize,
    /// Bytes free in them (pieces resting count as held), and of the pieces
    /// resting before they are free.
    pub free: u64,
    pub resting: u64,
    /// Blocks under 25 % held, 25 to 75 %, over 75 %.
    pub by_use: [usize; 3],
    /// Blocks let go since the start; pieces cut from blocks not ripe.
    pub freed: u64,
    pub unripe: u64,
    pub fullest: bool,
}

/// The blocks of textures and of staging buffers ([`Census`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn census() -> [Census; 2] {
    // (One lock at a time.)
    let textures = lock(&*TEXTURES).census();
    let staging = lock(&*STAGING).census();
    [textures, staging]
}

/// For the memory line: the sweep's looks that counted the free room in the
/// blocks as used ([`sweep_room`]) and the bytes counted at the last; whether
/// that rule is on; and textures too big for a block, each an allocation of
/// its own ([`TOO_BIG`]): count and bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn rules() -> (bool, u64, u64, u64, u64) {
    (
        room_commit(),
        ROOM_COUNTED[0].load(Ordering::Relaxed),
        ROOM_COUNTED[1].load(Ordering::Relaxed),
        TOO_BIG[0].load(Ordering::Relaxed),
        TOO_BIG[1].load(Ordering::Relaxed),
    )
}

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

// (Made at the first use: the sizes of their blocks are read from the
// environment. The same locks as before, nothing taken to make them.)
static TEXTURES: std::sync::LazyLock<Mutex<Pool<ID3D12Heap>>> = std::sync::LazyLock::new(|| {
    Mutex::new(Pool::new(SPARE_KEPT, texture_block(), fullest_from("VICTORY_TEXTURE_PLACE")))
});
static STAGING: std::sync::LazyLock<Mutex<Pool<Upload>>> = std::sync::LazyLock::new(|| {
    Mutex::new(Pool::new(STAGING_KEPT, staging_block(), fullest_from("VICTORY_STAGING_PLACE")))
});

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Textures the title fills too big for a block of textures, each made an
/// allocation of its own: count and bytes since the start.
static TOO_BIG: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    lock(&*TEXTURES).bytes().saturating_sub(HELD.load(Ordering::Relaxed))
}

/// For the memory line: blocks of textures and of staging buffers, in MiB.
pub(crate) fn memory() -> [u64; 2] {
    let textures = lock(&*TEXTURES).bytes() >> 20;
    [textures, lock(&*STAGING).bytes() >> 20]
}

/// Part of a block of mapped upload memory, back in the pool when dropped.
pub(crate) struct StagingPiece(Piece);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        lock(&*STAGING).give(self.0, now());
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return None;
    }
    let _taken = crate::list::thin::timed(crate::list::thin::Cost::Staging);
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let (piece, memory, again) = lock(&*STAGING).take(bytes, 512, now(), || {
        // (`VICTORY_RESIDENCY=1`: no new block for a texture picked by index
        // while commit is short; those a draw samples now still get one.)
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        let (buffer, data) = host.upload_buffer(staging_block())?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    })?;
    let owned = StagingPiece(piece);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
    /// What [`counted`] was told of it.
    small: u64,
}

/// `VICTORY_POOL_STATS=1` (off unless set; from VIctory-NVIDIA ecfa1a6): the
/// textures in blocks are counted by the size of their pieces, and for each
/// one made the host is asked once more what it would hold at multiples of 4
/// KiB ([`small_placement`], `VICTORY_POOL_SMALL=1`, off here since two
/// device losses of 2026-11-25). The line ([`stats_line`]) says what that
/// placement would save before it is tried again. Theirs, on a card of 8
/// GiB: 13,748 textures that held 907 MB would have held 222 MB.
fn stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_STATS").is_some_and(|v| v == "1"))
}

/// The live textures by their piece's bytes (64 KiB and less, to 256 KiB, to
/// 1 MiB, to 4 MiB, more): how many, and the bytes.
static LIVE: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];
/// The live textures that could lie at multiples of 4 KiB and do not: how
/// many, the bytes their pieces hold, and the bytes they would hold there.
static SMALLER: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The class of a piece of `len` bytes in [`LIVE`].
fn class(len: u64) -> usize {
    match len {
        0..=0x1_0000 => 0,
        0x1_0001..=0x4_0000 => 1,
        0x4_0001..=0x10_0000 => 2,
        0x10_0001..=0x40_0000 => 3,
        _ => 4,
    }
}

/// A texture took a piece of `len` bytes (`made`) or gave it back; `small`:
/// the bytes it would hold at multiples of 4 KiB, 0 if it could not lie
/// there or was not asked ([`stats_on`]).
fn counted(live: &[[AtomicU64; 2]; 5], smaller: &[AtomicU64; 3], len: u64, small: u64, made: bool) {
    let step = |counter: &AtomicU64, by: u64| {
        if made {
            counter.fetch_add(by, Ordering::Relaxed);
        } else {
            counter.fetch_sub(by, Ordering::Relaxed);
        }
    };
    let class = &live[class(len)];
    step(&class[0], 1);
    step(&class[1], len);
    if small != 0 {
        step(&smaller[0], 1);
        step(&smaller[1], len);
        step(&smaller[2], small);
    }
}

/// The log's line of [`stats_on`], made with the memory lines; nothing
/// without the switch.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn stats_line() {
    if !stats_on() {
        return;
    }
    let live: [[u64; 2]; 5] = std::array::from_fn(|i| std::array::from_fn(|j| LIVE[i][j].load(Ordering::Relaxed)));
    let smaller: [u64; 3] = std::array::from_fn(|i| SMALLER[i].load(Ordering::Relaxed));
    let mb = |bytes: u64| bytes >> 20;
    tracing::info!(
        "textures in blocks by their piece (VICTORY_POOL_STATS=1): {} of 64 KiB ({} MB), {} to 256 KiB ({} MB), {} to 1 MiB ({} MB), {} to 4 MiB ({} MB), {} larger ({} MB); {} of them could lie at multiples of 4 KiB and would hold {} MB where they hold {} MB (VICTORY_POOL_SMALL=1)",
        live[0][0],
        mb(live[0][1]),
        live[1][0],
        mb(live[1][1]),
        live[2][0],
        mb(live[2][1]),
        live[3][0],
        mb(live[3][1]),
        live[4][0],
        mb(live[4][1]),
        smaller[0],
        mb(smaller[2]),
        mb(smaller[1]),
    );
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
            if stats_on() {
                counted(&LIVE, &SMALLER, gone.piece.len, gone.small, false);
            }
            lock(&*TEXTURES).give(gone.piece, now());
        }
        left
    }
}

/// Whether textures of 64 KiB and less are placed at multiples of 4 KiB in
/// their block, where the host allows it (`VICTORY_POOL_SMALL=1`; otherwise
/// at multiples of 64 KiB, as every other texture).
///
/// The two device losses of the night of 2026-11-25 with the pool in the
/// report (runs steps-ab2 and start-3) faulted in the same kind of texture:
/// 256x256, block-compressed, 7 levels, placed at a 4 KiB multiple that is no
/// 64 KiB one (offsets 0x406000 and 0x3fe6000 of their blocks), never used
/// before, read by the card the moment its slot was made; the descriptor's
/// base of both lies 0xa000 into the piece, on a 64 KiB multiple, and its
/// first level of 32 KiB from there ends 0x2000 past the piece. Why the card
/// faulted there is not proven; textures at 64 KiB multiples have none of
/// that, for some memory (at most 60 KiB a small texture).
fn small_placement() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_POOL_SMALL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SMALL").is_some_and(|v| v != "0"))
}

/// Diagnostics: whether the card reads a pooled texture inside the piece it
/// was placed in. A block's address is taken as the lowest of its textures'
/// descriptor bases less their pieces' starts (a texture's first level may
/// lie past its piece's start, never before it); a texture whose first level
/// the card would read from past its piece's end is said loudly.
#[cfg(feature = "diagnostics")]
fn where_the_card_reads(heap: &ID3D12Heap, texture: &ID3D12Resource, piece: Piece) {
    static BLOCKS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
    static SAID: AtomicU64 = AtomicU64::new(0);
    let Some(base) = crate::book::address(texture) else { return };
    let Some(seen) = base.checked_sub(piece.start) else { return };
    let raw = heap.as_raw() as usize;
    let block = {
        let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        match blocks.iter_mut().find(|b| b.0 == raw) {
            Some(b) => {
                b.1 = b.1.min(seen);
                b.1
            }
            None => {
                if blocks.len() >= 4096 {
                    blocks.remove(0);
                }
                blocks.push((raw, seen));
                seen
            }
        }
    };
    let into = base - block - piece.start;
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    // The first level's bytes, as a copy would have them.
    let mut level = 0u64;
    if let Some(host) = crate::host::made_host() {
        // SAFETY: plain query of a valid description.
        unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, None, None, None, Some(&raw mut level)) };
    }
    if into + level > piece.len {
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 50 || n.is_power_of_two() {
            // (Debug only: it assumes a texture's address is its block's
            // start and its piece's offset, which this driver does not
            // keep: 56 false alarms in run pool-1.)
            tracing::debug!(
                times = n,
                base = format_args!("{base:#x}"),
                piece_start = format_args!("{:#x}", piece.start),
                piece_len = format_args!("{:#x}", piece.len),
                into = format_args!("{into:#x}"),
                first_level_bytes = format_args!("{level:#x}"),
                width = desc.Width,
                height = desc.Height,
                levels = desc.MipLevels,
                format = desc.Format.0,
                "POOL: the card reads a pooled texture's first level past the end of the piece it was placed in"
            );
        }
    }
    // Every placement offset and where the first level lies, a few of them.
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    if into > 0 && SHOWN.fetch_add(1, Ordering::Relaxed) < 40 {
        tracing::info!(
            into = format_args!("{into:#x}"),
            piece_start = format_args!("{:#x}", piece.start),
            piece_len = format_args!("{:#x}", piece.len),
            width = desc.Width,
            height = desc.Height,
            levels = desc.MipLevels,
            format = desc.Format.0,
            alignment = desc.Alignment,
            "pool: a texture's first level lies past its piece's start"
        );
    }
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let raw = texture.as_raw() as usize;
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|r| r.1 + 1000 < now) {
            recent.pop_front();
        }
        recent.push_back((raw, now));
    }
    unseen_now(raw);
}

thread_local! {
    /// [`texture`] just turned down a texture as too big for a block made
    /// smaller than [`BLOCK`] ([`take_too_big`]).
    static TOO_BIG_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the last [`texture`] on this thread turned its texture down as
/// too big for a block made smaller than [`BLOCK`]; asked once.
pub(crate) fn take_too_big() -> bool {
    TOO_BIG_NOW.replace(false)
}

/// A texture too big for a block, made an allocation of its own by the
/// caller ([`take_too_big`]): its slots wait for the lists sent before it as
/// a piece's do ([`begun_before`]), not counted [`fresh`].
pub(crate) fn made_alone(texture: &ID3D12Resource) {
    unseen_now(texture.as_raw() as usize);
}

fn unseen_now(raw: usize) {
    let begun = crate::host::submissions().0;
    NEWEST_BEGUN.fetch_max(begun, Ordering::Relaxed);
    let mut unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    let finished = crate::host::submissions().1;
    // Those every submission begun before them has left behind are no
    // one's concern any more (and a raw pointer may come again).
    unseen.retain(|_, b| *b > finished);
    unseen.insert(raw, begun);
}

/// Pooled textures made while submissions begun before them may still run:
/// the submissions begun when each was made.
static UNSEEN: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, u64>>> = std::sync::LazyLock::new(Default::default);
/// The newest of those numbers (nothing to look up once it has finished).
static NEWEST_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Whether a texture was made in a block while a submission begun before
/// it may still run ([`begun_before`]).
pub(crate) fn any_unseen() -> bool {
    NEWEST_BEGUN.load(Ordering::Relaxed) > crate::host::submissions().1
}

/// The submissions begun when `texture` was made in a block, if one of
/// those may still be on the card: lists already sent then must not find it
/// in a slot they read by index ([`crate::descriptor::host::show_new_later`]).
/// Every device loss with the pool in the report (runs n08, n11, n15,
/// steps-ab2, start-3 and the user's play-1125-2107) was a page fault at the
/// first byte of a texture made that very millisecond, its title slot
/// changed "at once" while lists sent before it read that slot by index.
pub(crate) fn begun_before(texture: &ID3D12Resource) -> Option<u64> {
    if !any_unseen() {
        return None;
    }
    let finished = crate::host::submissions().1;
    let raw = texture.as_raw() as usize;
    let unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    unseen.get(&raw).copied().filter(|&begun| begun > finished)
}

/// The private data a texture cut from a block carries: what gives its
/// piece back ([`give_back_with`]).
const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);

/// Whether `texture` lies in a block of ours (it may then lie where another
/// texture did, and its first upload is told to the card with an aliasing
/// barrier). One made an allocation of its own, too big for a block
/// ([`made_alone`]), does not: the host refuses an aliasing barrier for it,
/// and the list it is in does not close ("a host state prelude did not
/// record", 0x80070057: what ended the run with blocks of 8 MiB, where 150
/// MB of textures were made alone in 9 s). From VIctory-NVIDIA cc3b465.
pub(crate) fn is_pooled(texture: &ID3D12Resource) -> bool {
    if !on() {
        return false;
    }
    let mut size = 0u32;
    // SAFETY: a live resource; asks only whether the data is there (its size).
    unsafe { texture.GetPrivateData(&KEY, &mut size, None) }.is_ok()
}

/// Makes `texture` give `piece` back when the last reference to it goes.
fn give_back_with(texture: &ID3D12Resource, piece: Piece, small: u64) {
    let made = Box::into_raw(Box::new(Reclaim { methods: &RECLAIM.0, references: AtomicU32::new(1), piece, small }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive.
            std::mem::forget(object);
        }
    }
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    TOO_BIG_NOW.set(false);
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most) and [`small_placement`] says so: 64 KiB
    // each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = if small_placement() { u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) } else { 0 };
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    // For the count ([`stats_on`]): what its piece would be at multiples of
    // 4 KiB, if it does not lie at those and the host would have it there.
    let small = if stats_on() && info.Alignment > u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) {
        let mut at = d;
        at.Alignment = u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT);
        // SAFETY: a plain query.
        let there = unsafe { device.GetResourceAllocationInfo(0, &[at]) };
        if there.SizeInBytes != u64::MAX && there.Alignment == at.Alignment { there.SizeInBytes } else { 0 }
    } else {
        0
    };
    let ripe = Ripe::now();
    // Too big for a block: an allocation of its own (the caller's), as
    // those over 64 MiB always were. With smaller blocks
    // (`VICTORY_TEXTURE_BLOCK_MB`) there are more of them, new memory when
    // the card first reads them as a piece of an unripe block is: their slots
    // wait for the lists sent before them as those pieces' do ([`made_alone`]).
    let largest = if ripe.ahead > 0 { texture_block() } else { texture_block() / 2 };
    if info.SizeInBytes > largest {
        TOO_BIG[0].fetch_add(1, Ordering::Relaxed);
        TOO_BIG[1].fetch_add(info.SizeInBytes, Ordering::Relaxed);
        TOO_BIG_NOW.set(texture_block() < BLOCK);
        return None;
    }
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let (piece, heap, again) = lock(&*TEXTURES).take_ripe(info.SizeInBytes, info.Alignment.max(1), now(), ripe, || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: texture_block(),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            tracing::warn!(error = %e, "no block of texture memory");
        }
        if let Some(h) = &heap
            && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
        {
            tracing::warn!(error = %e, "a block of texture memory is not resident");
            return None;
        }
        heap
    })?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            if stats_on() {
                counted(&LIVE, &SMALLER, piece.len, small, true);
            }
            give_back_with(&made, piece, small);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                where_the_card_reads(&heap, &made, piece);
                crate::book::block(&heap, &made, piece.start, texture_block());
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&*TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            lock(&*TEXTURES).give(piece, now());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2, BLOCK, false);
        let calls = std::cell::Cell::new(0);
        let refuse = || {
            calls.set(calls.get() + 1);
            None
        };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, || Some(1)).is_some());
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT, BLOCK, false);
        let (held, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(2)).unwrap();
        pool.give(resting, 0);
        for i in 0..12 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    /// A texture in a block is known as one, a texture of its own is not;
    /// and the host does refuse an aliasing barrier for the second, at the
    /// list's close, which is why the first upload asks ([`is_pooled`]).
    #[test]
    fn only_a_texture_in_a_block_takes_an_aliasing_barrier() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        let Some(host) = crate::host::host() else {
            return; // no host GPU
        };
        let device = &host.device;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut alone: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a small card texture.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut alone,
                )
                .expect("a texture of its own");
        }
        let alone = alone.unwrap();
        assert!(!is_pooled(&alone));
        // What a prelude records for a first upload, and whether it closes.
        let closes = |texture: &ID3D12Resource| -> windows::core::Result<()> {
            // SAFETY: a list of our own, recorded and closed here; the
            // barrier borrows the texture for the call.
            unsafe {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: std::mem::ManuallyDrop::new(None),
                            pResourceAfter: std::mem::transmute_copy(texture),
                        }),
                    },
                }]);
                list.Close()
            }
        };
        let refused = closes(&alone).expect_err("an aliasing barrier for a texture of its own");
        assert_eq!(refused.code(), windows::Win32::Foundation::E_INVALIDARG);
        if !on() {
            return; // `VICTORY_POOL=0`
        }
        // SAFETY: a description of ours.
        let Some(pooled) = (unsafe { texture(device, &raw const desc, D3D12_RESOURCE_STATE_COPY_DEST) }) else {
            return; // the host gave no block
        };
        assert!(is_pooled(&pooled));
        closes(&pooled).expect("an aliasing barrier for a texture in a block");
    }

    /// `VICTORY_POOL_STATS`: textures are counted by their piece's size
    /// (their class borders as VIctory-NVIDIA ecfa1a6's test), those that
    /// could lie at multiples of 4 KiB with what they would hold there, and
    /// a texture that goes is taken out again.
    #[test]
    fn textures_are_counted_by_their_piece() {
        assert_eq!([0, 0x1_0000, 0x1_0001, 0x4_0000, 0x4_0001, 0x10_0000, 0x40_0000, 0x40_0001, u64::MAX].map(class), [0, 0, 1, 1, 2, 2, 3, 4, 4]);
        let live: [[AtomicU64; 2]; 5] = Default::default();
        let smaller: [AtomicU64; 3] = Default::default();
        let read = |live: &[[AtomicU64; 2]; 5], smaller: &[AtomicU64; 3]| {
            (live.each_ref().map(|c| [c[0].load(Ordering::Relaxed), c[1].load(Ordering::Relaxed)]), smaller.each_ref().map(|c| c.load(Ordering::Relaxed)))
        };
        // Two small ones (one could lie at 4 KiB and hold 8 KiB there), a
        // middle one, a big one.
        counted(&live, &smaller, 0x1_0000, 0x2000, true);
        counted(&live, &smaller, 0x1_0000, 0, true);
        counted(&live, &smaller, 0x8_0000, 0, true);
        counted(&live, &smaller, 0x100_0000, 0, true);
        assert_eq!(read(&live, &smaller), ([[2, 0x2_0000], [0, 0], [1, 0x8_0000], [0, 0], [1, 0x100_0000]], [1, 0x1_0000, 0x2000]));
        // What goes is taken out, with what was told of it.
        counted(&live, &smaller, 0x1_0000, 0x2000, false);
        counted(&live, &smaller, 0x100_0000, 0, false);
        assert_eq!(read(&live, &smaller), ([[1, 0x1_0000], [0, 0], [1, 0x8_0000], [0, 0], [0, 0]], [0, 0, 0]));
    }

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        assert_eq!(spares(Some([100, 84, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([100, 85, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([100, 10, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
    }

    #[test]
    fn empty_blocks_leave_the_commit_reserve() {
        const MB: u64 = 1 << 20;
        let reserve = 2048 * MB;
        // At the start of a run on this PC (8 to 28 GB left): more than the
        // card's rule keeps.
        assert!(spares_by_commit(8192 * MB, 0, reserve) >= SPARE_KEPT);
        assert!(spares_by_commit(28 << 30, 0, reserve) >= SPARE_KEPT);
        // In play (0.3 to 1.5 GB left): no more than the card's tight rule.
        assert_eq!(spares_by_commit(300 * MB, 2 * BLOCK, reserve), SPARE);
        assert_eq!(spares_by_commit(1536 * MB, 2 * BLOCK, reserve), SPARE);
        // 1.5 GB left with 20 empty blocks (1.25 GiB) held: 12 stay, and
        // with the 8 let go (2 GB left) still 12, not more.
        assert_eq!(spares_by_commit(1536 * MB, 20 * BLOCK, reserve), 12);
        assert_eq!(spares_by_commit(2048 * MB, 12 * BLOCK, reserve), 12);
        // Nothing left: the card's floor all the same.
        assert_eq!(spares_by_commit(0, 0, reserve), SPARE);
        assert!(spares_by_commit(u64::MAX, u64::MAX, reserve) > SPARE_KEPT);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE, BLOCK, false);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE, BLOCK, false);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT, BLOCK, false);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    const MB: u64 = 1 << 20;

    /// Takes `len` bytes from the lowest place of block `i` by hand.
    fn fill<B: Clone>(pool: &mut Pool<B>, i: usize, len: u64) -> u64 {
        let b = pool.blocks[i].as_mut().unwrap();
        b.held += len;
        b.free.take(len, 1).unwrap()
    }

    #[test]
    fn fullest_fit_picks_the_fullest_block_with_a_place() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, 8 * MB, true);
        for i in 0..5 {
            pool.add(i, 0);
        }
        // Held: 1, 6, 3, 7.5 MiB; block 4 holds 4 MiB with 2 MiB free twice
        // (no place for 3 MiB).
        fill(&mut pool, 0, MB);
        fill(&mut pool, 1, 6 * MB);
        fill(&mut pool, 2, 3 * MB);
        fill(&mut pool, 3, 15 * MB / 2);
        let at: Vec<u64> = (0..4).map(|_| fill(&mut pool, 4, 2 * MB)).collect();
        for &start in [at[0], at[2]].iter() {
            let b = pool.blocks[4].as_mut().unwrap();
            b.free.give(start, 2 * MB);
            b.held -= 2 * MB;
        }
        let all = |_: &Block<u32>| true;
        // 1 MiB: block 3 is the fullest but has 0.5 MiB; then 1 (6 MiB held).
        assert_eq!(fullest_fit(&pool.blocks, pool.block, MB, 65536, all), Some(1));
        assert_eq!(fullest_fit(&pool.blocks, pool.block, MB / 4, 65536, all), Some(3));
        // 3 MiB: block 4 (4 MiB held, 4 free) has no place for it; block 2 has.
        assert_eq!(fullest_fit(&pool.blocks, pool.block, 3 * MB, 65536, all), Some(2));
        // A block left out (as one not ripe is) is not taken.
        assert_eq!(fullest_fit(&pool.blocks, pool.block, MB, 65536, |b: &Block<u32>| b.memory != 1), Some(4));
        assert_eq!(fullest_fit(&pool.blocks, pool.block, 9 * MB, 65536, all), None);
        // Through the pool: the same, and the piece's bytes count as held.
        let (p, memory, _) = pool.take(MB, 65536, 0, || None).unwrap();
        assert_eq!((p.block, memory), (1, 1));
        assert_eq!(pool.blocks[1].as_ref().unwrap().held, 7 * MB);
        // First by number (as before): block 0.
        pool.fullest = false;
        assert_eq!(pool.take(MB, 65536, 0, || None).unwrap().0.block, 0);
    }

    #[test]
    fn fullest_placement_lets_a_block_empty_and_go() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, 8 * MB, true);
        let n = std::cell::Cell::new(0);
        let make = || {
            n.set(n.get() + 1);
            Some(n.get())
        };
        // Two blocks full.
        let a: Vec<Piece> = (0..16).map(|_| pool.take(MB, 65536, 0, make).unwrap().0).collect();
        assert_eq!(pool.blocks(), 2);
        // Block 1 gives back all but one, block 0 half: new pieces go to
        // block 0 (fuller) while block 1 has more room.
        for p in a.iter().filter(|p| p.block == 1).skip(1).chain(a.iter().filter(|p| p.block == 0).take(4)) {
            pool.give(*p, 0);
        }
        pool.rested(REST);
        for _ in 0..4 {
            assert_eq!(pool.take(MB, 65536, REST, make).unwrap().0.block, 0);
        }
        // Its last one back: block 1 is empty and, past the spares, goes.
        let last = *a.iter().find(|p| p.block == 1).unwrap();
        pool.give(last, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!((pool.blocks(), pool.freed), (1, 1));
    }

    #[test]
    fn small_blocks_keep_the_same_bytes_spare() {
        assert_eq!(blocks_of(2, BLOCK), 2);
        assert_eq!(blocks_of(2, 8 * MB), 16);
        assert_eq!(blocks_of(1, 48 * MB), 2);
        assert_eq!(blocks_of(0, 8 * MB), 0);
        assert!(blocks_of(usize::MAX, 4 * MB) > 1 << 40);
        // 40 empty blocks of 8 MiB, two of 64 MiB kept: 16 stay.
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, 8 * MB, false);
        for i in 0..40 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE, true);
        assert_eq!((pool.blocks(), pool.freed, pool.empty_bytes()), (16, 24, 2 * BLOCK));
        // Staging keeps at most 8 of 64 MiB: 64 of 8 MiB.
        let mut staging: Pool<u32> = Pool::new(STAGING_KEPT, 8 * MB, false);
        for i in 0..80 {
            staging.add(i, 0);
        }
        staging.reclaim(0, SPARE_KEPT, true);
        assert_eq!(staging.blocks(), 64);
        // Not pooled: more than half a block without blocks made ahead.
        assert!(staging.take(4 * MB + 1, 512, 0, || Some(0)).is_none());
        assert!(staging.take(4 * MB, 512, 0, || Some(0)).is_some());
    }

    #[test]
    fn small_blocks_are_made_ahead_by_bytes_and_cut_ripe() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT, 8 * MB, true);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        // Nothing runs: the first block at once, then a 64 MiB block's
        // worth ahead for each piece (8 of 8 MiB), up to 2 of 64 MiB: 16.
        pool.take_ripe(MB, 65536, 0, at(0, 0), make).unwrap();
        assert_eq!(made.get(), 9);
        pool.take_ripe(MB, 65536, 0, at(0, 0), make).unwrap();
        assert_eq!((made.get(), pool.empty(), pool.empty_bytes()), (17, 16, 2 * BLOCK));
        pool.take_ripe(MB, 65536, 0, at(0, 0), make).unwrap();
        assert_eq!(made.get(), 17);
        // Lists run (5 begun, 4 finished): the 128 MiB ripe are cut first,
        // whole blocks of them; those made meanwhile are not ripe.
        for _ in 0..16 {
            let (_, memory, _) = pool.take_ripe(8 * MB, 65536, 0, at(5, 4), make).unwrap();
            assert!(memory <= 17, "block {memory} was made while lists ran");
        }
        assert_eq!(pool.unripe, 0);
        assert_eq!(pool.empty(), 16);
        // The ripe room is gone: the oldest unripe block, said.
        pool.take_ripe(8 * MB, 65536, 0, at(5, 4), make).unwrap();
        assert_eq!(pool.unripe, 1);
        // Once 5 has finished they are ripe.
        pool.take_ripe(8 * MB, 65536, 0, at(6, 5), make).unwrap();
        assert_eq!(pool.unripe, 1);
        // More than a block: not pooled (an allocation of its own).
        assert!(pool.take_ripe(8 * MB + 1, 65536, 0, at(6, 5), make).is_none());
    }

    #[test]
    fn room_counts_as_used_only_while_commit_is_short() {
        assert_eq!(sweep_room_of(900 * MB, false, SPARE), 900 * MB);
        assert_eq!(sweep_room_of(900 * MB, true, SPARE), 2 * BLOCK);
        assert_eq!(sweep_room_of(100 * MB, true, SPARE), 100 * MB);
    }

    /// A texture placed in a heap holds no reference to it that its count
    /// shows (this host, 2026-11-25: 1 before placing, 1 with the texture):
    /// the pool must not count on one, and does not (a block goes only with
    /// every piece back and rested, [`Pool::rested`]). Said here, and the
    /// count is the same again once the texture went.
    #[test]
    fn a_placed_texture_holds_its_heap() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 1 << 20,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.unwrap();
        let heap = heap.unwrap();
        let before = crate::host::references(&heap);
        let texture_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a live heap, a valid description.
        unsafe { host.device.CreatePlacedResource(&heap, 0, &texture_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.unwrap();
        let made = made.unwrap();
        let held = crate::host::references(&heap);
        println!("heap references: {before} before placing, {held} with a texture in it");
        assert!(held >= before);
        drop(made);
        assert_eq!(crate::host::references(&heap), before);
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&*TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&*STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }
}
