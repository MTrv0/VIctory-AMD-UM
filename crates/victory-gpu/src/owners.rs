//! Our D3D12 buffers alive, by where their memory is, for the memory line by
//! owner (diagnostics): the `MADE` counters of `crate::host` say what was
//! made since the start ("made so far: .. upload buffers .. MB"), not what is
//! alive, and the memory map sees the driver's regions ("write-combined
//! (buffers shared with the card)") without their owners. Each buffer made
//! by the host's buffer calls is counted here until the device lets it go:
//! an object of ours its private data holds says so when it is released.
//!
//! Every kind, the card's own memory too, is that many bytes of the
//! process's private commit; only the PC's kinds take physical memory as
//! they are written.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{ID3D12Object, ID3D12Resource};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Where a buffer's memory is.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// The upload heap (the PC's memory, write-combined).
    Upload = 0,
    /// The PC's memory, write-back, that shaders read and write (host
    /// copies' CPU sides, windows of title memory).
    Shared = 1,
    /// The read-back heap.
    ReadBack = 2,
    /// The card's memory the CPU maps.
    CardMapped = 3,
    /// The card's own memory.
    Card = 4,
}

pub(crate) const KINDS: usize = 5;

/// A slot past the kinds that only a test counts in.
#[cfg(test)]
const TESTS: usize = KINDS;

/// Per kind: buffers alive, and their bytes (and the tests' slot).
static LIVE: [[AtomicU64; 2]; KINDS + 1] = [const { [const { AtomicU64::new(0) }; 2] }; KINDS + 1];

/// Buffers alive and their bytes, by [`Kind`].
pub(crate) fn live() -> [[u64; 2]; KINDS] {
    std::array::from_fn(|k| [LIVE[k][0].load(Ordering::Relaxed), LIVE[k][1].load(Ordering::Relaxed)])
}

#[repr(C)]
struct Notice {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    kind: usize,
    bytes: u64,
    /// Where the buffer was asked for ([`made_by`]).
    caller: Option<Caller>,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}
static NOTICE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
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
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Notice>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Notice>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Notice>());
            LIVE[gone.kind][0].fetch_sub(1, Ordering::Relaxed);
            LIVE[gone.kind][1].fetch_sub(gone.bytes, Ordering::Relaxed);
            if let Some(caller) = gone.caller {
                by_caller(caller, gone.bytes, false);
            }
        }
        left
    }
}

/// Counts `buffer` of `bytes` as `kind` while it lives.
pub(crate) fn made(buffer: &ID3D12Resource, kind: Kind, bytes: u64) {
    counted(buffer, kind as usize, bytes, None);
}

/// The line of code that asked for a buffer: its file and line.
type Caller = (&'static str, u32);

/// Write-back buffers alive by the line that asked for them, and their bytes
/// ([`made_by`]).
static BY_CALLER: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<Caller, [u64; 2]>>> =
    std::sync::LazyLock::new(Default::default);

fn by_caller(caller: Caller, bytes: u64, up: bool) {
    let mut all = BY_CALLER.lock().unwrap_or_else(|e| e.into_inner());
    let n = all.entry(caller).or_default();
    if up {
        n[0] += 1;
        n[1] += bytes;
    } else {
        n[0] = n[0].saturating_sub(1);
        n[1] = n[1].saturating_sub(bytes);
    }
}

/// As [`made`], and counted by `caller`, the line of code that asked for it
/// (`crate::host::Host::shared_buffer`'s caller): who holds the
/// gigabytes of write-back buffers.
pub(crate) fn made_by(buffer: &ID3D12Resource, kind: Kind, bytes: u64, caller: &'static std::panic::Location<'static>) {
    counted(buffer, kind as usize, bytes, Some((caller.file(), caller.line())));
}

fn counted(buffer: &ID3D12Resource, k: usize, bytes: u64, caller: Option<Caller>) {
    const KEY: GUID = GUID::from_u128(0x7b1e_43a0_5d2c_4e8f_9a61_0c3d_52e8_f417);
    let Ok(object) = buffer.cast::<ID3D12Object>() else { return };
    // Rounded as the device places a buffer (64 KiB).
    let bytes = bytes.max(1).next_multiple_of(64 << 10);
    let notice =
        Box::into_raw(Box::new(Notice { methods: &NOTICE.0, references: AtomicU32::new(1), kind: k, bytes, caller }));
    LIVE[k][0].fetch_add(1, Ordering::Relaxed);
    LIVE[k][1].fetch_add(bytes, Ordering::Relaxed);
    if let Some(caller) = caller {
        by_caller(caller, bytes, true);
    }
    // SAFETY: a COM object of ours with one reference, which this drops; the
    // object takes its own and releases it when it goes.
    unsafe {
        let notice = IUnknown::from_raw(notice.cast());
        if object.SetPrivateDataInterface(&KEY, &notice).is_err() {
            // Not counted after all: `notice` goes now and takes it back.
        }
    }
}

/// The line beside the memory line ("memory: .. MB private .."): our
/// buffers alive by kind, against the private bytes and the card's memory
/// in use (all of it private commit), and what neither names.
pub(crate) fn line(private: u64, card_in_use: u64) {
    tracing::info!("{}", line_text(&live(), private, card_in_use));
    let by: Vec<(Caller, [u64; 2])> =
        BY_CALLER.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(c, n)| (*c, *n)).collect();
    tracing::info!("{}", callers_text(by));
}

/// The write-back buffers alive by who asked for them: the eight that hold
/// the most bytes, and the rest.
fn callers_text(mut by: Vec<(Caller, [u64; 2])>) -> String {
    const MB: u64 = 1 << 20;
    by.retain(|(_, n)| n[0] > 0);
    by.sort_by(|a, b| b.1[1].cmp(&a.1[1]).then(a.0.cmp(&b.0)));
    let all = by.iter().fold([0u64; 2], |s, (_, n)| [s[0] + n[0], s[1] + n[1]]);
    let top: Vec<String> = by
        .iter()
        .take(8)
        .map(|((file, line), n)| {
            let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
            format!("{file}:{line} {} MB in {}", n[1] / MB, n[0])
        })
        .collect();
    let rest = by.iter().skip(8).fold([0u64; 2], |s, (_, n)| [s[0] + n[0], s[1] + n[1]]);
    format!(
        "memory by owner, the write-back buffers alive by the line that asked for them (shared_buffer's callers): {} MB in {} from {} \
         lines; the most: {}; the rest {} MB in {}",
        all[1] / MB,
        all[0],
        by.len(),
        if top.is_empty() { "none".to_owned() } else { top.join(", ") },
        rest[1] / MB,
        rest[0]
    )
}

fn line_text(live: &[[u64; 2]; KINDS], private: u64, card_in_use: u64) -> String {
    const MB: u64 = 1 << 20;
    let of = |k: Kind| live[k as usize];
    let pc = of(Kind::Upload)[1] + of(Kind::Shared)[1] + of(Kind::ReadBack)[1];
    let rest = private.saturating_sub(card_in_use).saturating_sub(pc);
    format!(
        "memory by owner (MB): our buffers alive: upload {} in {}, write-back {} in {}, read-back {} in {}, card-mapped {} in {}, \
         card {} in {}; of them in the PC's memory {}; private {} of which the card's memory in use {} (all of it private commit), \
         the rest {} (private less the card's use and our buffers in the PC's memory: the driver's command memory, the title's \
         heaps, our own allocations, libraries)",
        of(Kind::Upload)[1] / MB,
        of(Kind::Upload)[0],
        of(Kind::Shared)[1] / MB,
        of(Kind::Shared)[0],
        of(Kind::ReadBack)[1] / MB,
        of(Kind::ReadBack)[0],
        of(Kind::CardMapped)[1] / MB,
        of(Kind::CardMapped)[0],
        of(Kind::Card)[1] / MB,
        of(Kind::Card)[0],
        pc / MB,
        private / MB,
        card_in_use / MB,
        rest / MB,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer is counted while it lives, and not after (in the slot only
    /// this test uses: other tests make buffers meanwhile).
    #[test]
    fn a_buffer_is_counted_while_it_lives() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let (buffer, _) = host.upload_buffer(1 << 16).unwrap();
        let count = || [LIVE[TESTS][0].load(Ordering::Relaxed), LIVE[TESTS][1].load(Ordering::Relaxed)];
        counted(&buffer, TESTS, (3 << 20) + 5, None);
        assert_eq!(count(), [1, 3 << 20 | 64 << 10], "rounded to 64 KiB");
        let again = buffer.clone();
        drop(buffer);
        assert_eq!(count()[0], 1, "alive while a reference is");
        drop(again);
        assert_eq!(count(), [0, 0]);
    }

    /// The callers' line names the eight that hold the most, by file name and
    /// line, and sums the rest; callers with nothing alive are left out.
    #[test]
    fn the_callers_line_names_the_largest_holders() {
        const MB: u64 = 1 << 20;
        let mut by: Vec<(Caller, [u64; 2])> =
            (1..=10).map(|i| (("crates\\victory-gpu\\src\\shadow.rs", i), [i as u64, i as u64 * MB])).collect();
        by.push((("src/indirect.rs", 7), [0, 0]));
        let text = callers_text(by);
        assert!(text.contains(": 55 MB in 55 from 10 lines; the most: shadow.rs:10 10 MB in 10, shadow.rs:9 9 MB in 9,"), "{text}");
        assert!(text.contains("shadow.rs:3 3 MB in 3; the rest 3 MB in 3"), "{text}");
        assert!(!text.contains("indirect"), "{text}");
        assert!(callers_text(Vec::new()).contains("the most: none"));
    }

    #[test]
    fn the_line_says_what_is_left_without_an_owner() {
        const MB: u64 = 1 << 20;
        let mut live = [[0u64; 2]; KINDS];
        live[Kind::Upload as usize] = [649, 2900 * MB];
        live[Kind::Shared as usize] = [3000, 700 * MB];
        live[Kind::Card as usize] = [300, 100 * MB];
        let text = line_text(&live, 14_000 * MB, 9_444 * MB);
        assert!(text.starts_with("memory by owner (MB): our buffers alive: upload 2900 in 649, write-back 700 in 3000,"), "{text}");
        assert!(text.contains("card 100 in 300; of them in the PC's memory 3600; private 14000 of which the card's memory in use 9444"));
        assert!(text.contains("the rest 956 (private less"), "{text}");
        // More named than there is: nothing is left, not less than nothing.
        assert!(line_text(&live, 1_000 * MB, 9_444 * MB).contains("the rest 0 ("));
    }
}
