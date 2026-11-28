//! `VICTORY_LAZY_COMMIT=1` (off unless set): a big region the title asks
//! committed from `XMemVirtualAlloc` is reserved only, with the same flags
//! (write watch) and protection, and committed a chunk at a time on first
//! touch. Measured: of the 4.6 GB the title commits that way, 3.1-3.7 GB is
//! not in our working set a minute into the world; commit is what the runs
//! die of. The console commits at the call, and nothing in its contract
//! lets the title see when a page gets its backing (agents-1128 01).
//!
//! - A user-mode touch (the title's, ours, the GPU side's safe copies) of a
//!   reserved page faults into [`on_fault`], which commits the chunk around
//!   it, zeroed as a fresh commit is, and goes on. Registered ahead of the
//!   GPU side's handler (which fails a safe copy on any fault it does not
//!   know): see [`install`].
//! - A kernel write or read of a reserved page does not fault into any
//!   handler: the call fails (`ERROR_NOACCESS`). So every path of ours that
//!   hands title memory to the kernel calls [`commit_range`] first, and the
//!   title's own host calls that take a buffer are wrapped here
//!   ([`module`]). What is not wrapped is listed in
//!   `target\agents-1128\impl-lazy-commit.md`.
//! - The title's `VirtualQuery` and `XMemVirtualQuery` see the whole region
//!   committed with the protection it asked for; `VirtualProtect` and
//!   `VirtualLock` commit their range first; `MEM_RESET` touches only what is
//!   committed.
//!
//! The handler takes no lock and allocates nothing: the regions are a fixed
//! table of atomics, changed under a lock the handler never takes.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, Once, OnceLock};

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY, VirtualAlloc, VirtualQuery,
};
use windows_sys::core::BOOL;

use crate::modules::files::host;
use crate::{HleExport, HleModule};

const MIB: usize = 1 << 20;
const PAGE: usize = 4096;

/// Whether the switch is on: `VICTORY_LAZY_COMMIT=1`, and none of the
/// settings under which the GPU side reads or writes title memory through
/// the kernel (or needs it committed) is set. Read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let set = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v.trim() == value);
        if !set("VICTORY_LAZY_COMMIT", "1") {
            return false;
        }
        // The GPU side's copies in and out of title memory go through the
        // kernel with safe copies off (`host::read`, `host::write_mapped`);
        // its "is it committed" asks the kernel with the query on
        // (`texture::committed_by_query`); in-place heaps open title memory
        // as host heaps, which must be committed.
        let refused = if set("VICTORY_SAFE_COPY", "0") {
            Some("VICTORY_SAFE_COPY=0")
        } else if set("VICTORY_COMMITTED_QUERY", "1") {
            Some("VICTORY_COMMITTED_QUERY=1")
        } else if std::env::var("VICTORY_INPLACE").is_ok_and(|v| !matches!(v.trim(), "" | "0")) {
            Some("VICTORY_INPLACE")
        } else {
            None
        };
        if let Some(why) = refused {
            tracing::warn!("VICTORY_LAZY_COMMIT=1 is not taken with {why}: title memory is committed at the call");
            return false;
        }
        tracing::info!(
            min_mb = min_bytes() / MIB,
            chunk_kb = chunk() >> 10,
            "VICTORY_LAZY_COMMIT=1: big committed regions of XMemVirtualAlloc are committed on first touch"
        );
        true
    })
}

#[cfg(test)]
thread_local! {
    /// Tests turn the switch on for their own thread.
    pub(super) static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a committed region of `size` bytes with host protection
/// `protect` is to be made lazy.
pub(super) fn wanted(size: usize, protect: u32) -> bool {
    #[cfg(test)]
    let forced = FORCED.with(|f| f.get());
    #[cfg(not(test))]
    let forced = false;
    (forced || on()) && size >= min_bytes() && protect & PAGE_GUARD == 0 && protect & 0xff != PAGE_NOACCESS
}

/// `VICTORY_LAZY_COMMIT_MIN_MB`, default 64.
fn min_bytes() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_LAZY_COMMIT_MIN_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(64)
            * MIB
    })
}

/// `VICTORY_LAZY_COMMIT_CHUNK_KB`, default 2048: a power of two of at
/// least a page (rounded up to one).
fn chunk() -> usize {
    static CHUNK: OnceLock<usize> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        let kb = std::env::var("VICTORY_LAZY_COMMIT_CHUNK_KB").ok().and_then(|v| v.trim().parse::<usize>().ok());
        (kb.unwrap_or(2048) << 10).clamp(PAGE, 1 << 30).next_power_of_two()
    })
}

/// A lazy region: `[start, end)` and the host protection it commits with;
/// free while `start` is 0.
struct Slot {
    start: AtomicUsize,
    end: AtomicUsize,
    protect: AtomicU32,
}

const SLOTS: usize = 64;
static TABLE: [Slot; SLOTS] =
    [const { Slot { start: AtomicUsize::new(0), end: AtomicUsize::new(0), protect: AtomicU32::new(0) } }; SLOTS];
/// Below and above every region there has been (never narrowed): the
/// handler's first look.
static LOW: AtomicUsize = AtomicUsize::new(usize::MAX);
static HIGH: AtomicUsize = AtomicUsize::new(0);
/// Held where regions are added or taken out; never by the handler.
static EDIT: Mutex<()> = Mutex::new(());

/// For the memory line.
static REGIONS: AtomicU64 = AtomicU64::new(0);
static RESERVED: AtomicU64 = AtomicU64::new(0);
static TOUCHED: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
static FOR_KERNEL: AtomicU64 = AtomicU64::new(0);
static FOR_KERNEL_BYTES: AtomicU64 = AtomicU64::new(0);
static RETRIES: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static STACKS: AtomicU64 = AtomicU64::new(0);

/// The region `at` lies in: start, end, protection.
fn find(at: usize) -> Option<(usize, usize, u32)> {
    if at < LOW.load(Relaxed) || at >= HIGH.load(Relaxed) {
        return None;
    }
    TABLE.iter().find_map(|s| {
        let start = s.start.load(Acquire);
        if start == 0 || at < start {
            return None;
        }
        let end = s.end.load(Relaxed);
        (at < end).then(|| (start, end, s.protect.load(Relaxed)))
    })
}

/// Makes `[at, at + size)`, just reserved, a lazy region. False if the
/// table is full: then the caller commits it whole, as before.
pub(super) fn add(at: usize, size: usize, protect: u32) -> bool {
    install();
    let _edit = EDIT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = TABLE.iter().find(|s| s.start.load(Relaxed) == 0) else {
        tracing::warn!(size, "lazy commit: no room for another region; committed at the call");
        return false;
    };
    slot.end.store(at + size, Relaxed);
    slot.protect.store(protect, Relaxed);
    LOW.fetch_min(at, Relaxed);
    HIGH.fetch_max(at + size, Relaxed);
    slot.start.store(at, Release);
    let n = REGIONS.fetch_add(1, Relaxed) + 1;
    let mb = RESERVED.fetch_add(size as u64, Relaxed) / MIB as u64 + (size / MIB) as u64;
    tracing::info!(
        "lazy commit: title memory {at:#x}+{size:#x} ({} MB, protection {protect:#x}) reserved, committed by {} KiB on \
         first touch; {n} regions, {mb} MB so",
        size / MIB,
        chunk() >> 10
    );
    true
}

/// The title releases the allocation at `at`: no longer lazy (before the
/// host frees it, so that nothing commits into what comes there next).
pub(super) fn released(at: usize) {
    if REGIONS.load(Relaxed) == 0 {
        return;
    }
    let _edit = EDIT.lock().unwrap_or_else(|e| e.into_inner());
    for s in &TABLE {
        if s.start.load(Relaxed) == at && at != 0 {
            let end = s.end.load(Relaxed);
            s.start.store(0, Release);
            s.end.store(0, Relaxed);
            REGIONS.fetch_sub(1, Relaxed);
            RESERVED.fetch_sub((end - at) as u64, Relaxed);
        }
    }
}

/// What the host says of the page at `at`.
fn query(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    (n != 0).then_some(info)
}

/// Commits the reserved pages of `[from, to)` (page-aligned) with
/// `protect`, leaving committed ones as they are (their protection may be
/// the title's or the GPU side's guard). Returns the bytes committed, and
/// whether a commit failed. No lock, no allocation: the handler calls it.
fn commit_reserved(from: usize, to: usize, protect: u32) -> (usize, bool) {
    let (mut at, mut done, mut failed) = (from, 0, false);
    while at < to {
        let Some(info) = query(at) else { break };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(to);
        if next <= at {
            break;
        }
        if info.State == MEM_RESERVE {
            // SAFETY: reserved pages of a lazy region of the title's.
            let made = unsafe { VirtualAlloc(at as *const c_void, next - at, MEM_COMMIT, protect) };
            if made.is_null() {
                failed = true;
            } else {
                done += next - at;
            }
        }
        at = next;
    }
    (done, failed)
}

/// The chunk around `at`, cut to the region.
fn chunk_around(at: usize, start: usize, end: usize) -> (usize, usize) {
    let c = chunk();
    ((at & !(c - 1)).max(start), (at & !(c - 1)).saturating_add(c).min(end))
}

/// Whether the page at `at` is committed now and lets an access of this
/// kind (0 read, 1 write, 8 execute) through.
fn allowed(at: usize, access: usize) -> bool {
    let Some(info) = query(at) else { return false };
    let p = info.Protect;
    if info.State != MEM_COMMIT || p & PAGE_GUARD != 0 {
        return false;
    }
    let p = p & 0xff;
    match access {
        0 => p != PAGE_NOACCESS && p != 0,
        1 => matches!(p, PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY),
        _ => matches!(p, PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY),
    }
}

/// The first-chance handler: an access violation in a lazy region commits
/// what is reserved of the chunk around it and goes on. Any access
/// commits, reads too (the GPU side reads title memory it may not have
/// been given yet). Two threads on one chunk: the second finds nothing
/// reserved and goes on if the page lets it through now. What is not ours
/// (not in a region, or a committed page that refuses the access: a guard
/// of the GPU side's, the title's own protection) goes on to the next
/// handler.
unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched.
    let r = unsafe { &*(*info).ExceptionRecord };
    if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = r.ExceptionInformation[1];
    let Some((start, end, protect)) = find(at) else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    FAULTS.fetch_add(1, Relaxed);
    // A thread whose stack lies in the region: all of it is committed. The
    // kernel puts an exception's record below the stack pointer, and a
    // stack that grows into a reserved chunk would die there with no
    // handler called.
    // SAFETY: the context the system passes.
    let sp = unsafe { (*(*info).ContextRecord).Rsp } as usize;
    let (from, to) = if (start..end).contains(&sp) {
        STACKS.fetch_add(1, Relaxed);
        (start, end)
    } else {
        chunk_around(at, start, end)
    };
    let (done, failed) = commit_reserved(from, to, protect);
    TOUCHED.fetch_add(done as u64, Relaxed);
    if failed {
        FAILED.fetch_add(1, Relaxed);
    }
    if allowed(at, r.ExceptionInformation[0]) {
        EXCEPTION_CONTINUE_EXECUTION
    } else {
        EXCEPTION_CONTINUE_SEARCH
    }
}

/// Registers [`on_fault`], once, ahead of every handler there is by then.
/// The GPU side's (`victory_gpu::watch`) is made to register first: it is
/// otherwise registered at its first safe copy, which would put it ahead
/// of ours, and it fails a safe copy on any fault that is not one of its
/// guards'. Handlers registered later with "first" (the driver's compiler
/// guard, which looks only at the first 64 KiB; a title's own) run ahead of
/// ours.
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Taken and let go at once: no mapping changes, but the GPU side's
        // handler is registered by then.
        drop(victory_gpu::title_memory_remapping());
        // SAFETY: the handler touches only the table, atomics and the
        // host's memory calls.
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
    });
}

/// Commits what is reserved of the lazy regions in `[at, at + len)`, by
/// whole chunks: for a call that hands title memory to the kernel, whose
/// writes and reads fail on reserved pages instead of faulting. Cheap
/// outside the regions (a range check). True if anything was committed.
pub fn commit_range(at: usize, len: usize) -> bool {
    if len == 0 || REGIONS.load(Relaxed) == 0 {
        return false;
    }
    let end = at.saturating_add(len);
    if end <= LOW.load(Relaxed) || at >= HIGH.load(Relaxed) {
        return false;
    }
    let mut any = false;
    for s in &TABLE {
        let start = s.start.load(Acquire);
        let stop = s.end.load(Relaxed);
        if start == 0 || end <= start || at >= stop {
            continue;
        }
        let c = chunk();
        let from = (at.max(start) & !(c - 1)).max(start);
        let to = end.min(stop).div_ceil(c).saturating_mul(c).min(stop);
        let (done, failed) = commit_reserved(from, to, s.protect.load(Relaxed));
        if failed {
            FAILED.fetch_add(1, Relaxed);
        }
        if done != 0 {
            any = true;
            FOR_KERNEL.fetch_add(1, Relaxed);
            FOR_KERNEL_BYTES.fetch_add(done as u64, Relaxed);
            TOUCHED.fetch_add(done as u64, Relaxed);
        }
    }
    any
}

/// For a wrapped call that failed with `ERROR_NOACCESS` although its range
/// was committed first: commits it again and says whether to try once
/// more (counted).
pub fn retry(at: usize, len: usize) -> bool {
    let inside = find(at).is_some() || find(at.saturating_add(len.max(1) - 1)).is_some();
    if inside {
        commit_range(at, len);
        RETRIES.fetch_add(1, Relaxed);
    }
    inside
}

/// The memory line's words for this (nothing while no region was lazy).
pub(super) fn line() -> String {
    if REGIONS.load(Relaxed) + FAULTS.load(Relaxed) + FOR_KERNEL.load(Relaxed) == 0 {
        return String::new();
    }
    format!(
        "; lazy commit: {} regions, {} MB reserved, {} MB committed on touch so far, {} faults taken, {} ranges \
         ({} MB) committed for kernel calls, {} retries after ERROR_NOACCESS, {} failed commits, {} faults from a \
         stack in a region",
        REGIONS.load(Relaxed),
        RESERVED.load(Relaxed) / MIB as u64,
        TOUCHED.load(Relaxed) / MIB as u64,
        FAULTS.load(Relaxed),
        FOR_KERNEL.load(Relaxed),
        FOR_KERNEL_BYTES.load(Relaxed) / MIB as u64,
        RETRIES.load(Relaxed),
        FAILED.load(Relaxed),
        STACKS.load(Relaxed),
    )
}

/// The host's answer, with a reserved run of a lazy region told as what
/// the title asked for: committed, with its protection.
pub(super) fn as_committed(info: &mut MEMORY_BASIC_INFORMATION) {
    if info.State != MEM_RESERVE {
        return;
    }
    let base = info.BaseAddress as usize;
    if let Some((_, end, protect)) = find(base) {
        info.State = MEM_COMMIT;
        info.Protect = protect;
        info.RegionSize = info.RegionSize.min(end - base);
    }
}

// The title's host calls that hand its memory to the kernel, wrapped only
// while the switch is on.

extern "system" fn VirtualQuery_(at: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
    let n = host!("kernel32.dll", "VirtualQuery": extern "system" fn(*const c_void, *mut MEMORY_BASIC_INFORMATION, usize) -> usize)(at, out, len);
    if n >= size_of::<MEMORY_BASIC_INFORMATION>() && !out.is_null() {
        // SAFETY: the host filled it.
        as_committed(unsafe { &mut *out });
    }
    n
}

extern "system" fn VirtualQueryEx_(
    process: *mut c_void,
    at: *const c_void,
    out: *mut MEMORY_BASIC_INFORMATION,
    len: usize,
) -> usize {
    let n = host!("kernel32.dll", "VirtualQueryEx": extern "system" fn(*mut c_void, *const c_void, *mut MEMORY_BASIC_INFORMATION, usize) -> usize)(process, at, out, len);
    // SAFETY: a pseudo handle needs no closing.
    let ours = process as isize == -1 || process == unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    if ours && n >= size_of::<MEMORY_BASIC_INFORMATION>() && !out.is_null() {
        // SAFETY: the host filled it.
        as_committed(unsafe { &mut *out });
    }
    n
}

extern "system" fn VirtualProtect_(at: *const c_void, len: usize, protect: u32, old: *mut u32) -> BOOL {
    commit_range(at as usize, len);
    host!("kernel32.dll", "VirtualProtect": extern "system" fn(*const c_void, usize, u32, *mut u32) -> BOOL)(at, len, protect, old)
}

extern "system" fn VirtualLock_(at: *const c_void, len: usize) -> BOOL {
    commit_range(at as usize, len);
    host!("kernel32.dll", "VirtualLock": extern "system" fn(*const c_void, usize) -> BOOL)(at, len)
}

/// `MEM_RESET` and `MEM_RESET_UNDO` over a lazy region: only its committed
/// runs are told (a reserved page holds nothing to keep); the rest as is.
extern "system" fn VirtualAlloc_(at: *const c_void, len: usize, kind: u32, protect: u32) -> *mut c_void {
    use windows_sys::Win32::System::Memory::{MEM_RESET, MEM_RESET_UNDO};
    let real = host!("kernel32.dll", "VirtualAlloc": extern "system" fn(*const c_void, usize, u32, u32) -> *mut c_void);
    let reset = kind & (MEM_RESET | MEM_RESET_UNDO) != 0;
    if !reset || at.is_null() || find(at as usize).is_none() {
        return real(at, len, kind, protect);
    }
    let (mut p, end) = (at as usize & !(PAGE - 1), (at as usize).saturating_add(len));
    while p < end {
        let Some(info) = query(p) else { break };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if next <= p {
            break;
        }
        if info.State == MEM_COMMIT && real(p as *const c_void, next - p, kind, protect).is_null() {
            return std::ptr::null_mut();
        }
        p = next;
    }
    at.cast_mut()
}

/// A host call with a buffer, its range committed first; and once more
/// after `ERROR_NOACCESS` with nothing pending.
macro_rules! buffered {
    ($name:ident, $dll:literal, $real:literal, ($($arg:ident: $ty:ty),*) -> $ret:ty, $failed:expr, [$(($buf:expr, $len:expr)),*]) => {
        extern "system" fn $name($($arg: $ty),*) -> $ret {
            $(commit_range($buf as usize, $len as usize);)*
            let real = host!($dll, $real: extern "system" fn($($ty),*) -> $ret);
            let r = real($($arg),*);
            let failed: fn($ret) -> bool = $failed;
            // SAFETY: plain calls.
            if failed(r) && unsafe { windows_sys::Win32::Foundation::GetLastError() } == windows_sys::Win32::Foundation::ERROR_NOACCESS
                && (false $(|| retry($buf as usize, $len as usize))*)
            {
                return real($($arg),*);
            }
            r
        }
    };
}

type H = *mut c_void;
type P = *mut c_void;
buffered!(ReadFileEx_, "kernel32.dll", "ReadFileEx", (f: H, buf: P, len: u32, ov: P, done: P) -> BOOL, |r| r == 0, [(buf, len)]);
buffered!(WriteFile_, "kernel32.dll", "WriteFile", (f: H, buf: P, len: u32, n: *mut u32, ov: P) -> BOOL, |r| r == 0, [(buf, len)]);
buffered!(WriteFileEx_, "kernel32.dll", "WriteFileEx", (f: H, buf: P, len: u32, ov: P, done: P) -> BOOL, |r| r == 0, [(buf, len)]);
buffered!(DeviceIoControl_, "kernel32.dll", "DeviceIoControl",
    (d: H, code: u32, inb: P, inl: u32, outb: P, outl: u32, n: *mut u32, ov: P) -> BOOL, |r| r == 0, [(inb, inl), (outb, outl)]);
buffered!(GetFileInformationByHandleEx_, "kernel32.dll", "GetFileInformationByHandleEx",
    (f: H, class: u32, out: P, len: u32) -> BOOL, |r| r == 0, [(out, len)]);
buffered!(ReadDirectoryChangesW_, "kernel32.dll", "ReadDirectoryChangesW",
    (d: H, buf: P, len: u32, sub: BOOL, filter: u32, n: *mut u32, ov: P, done: P) -> BOOL, |r| r == 0, [(buf, len)]);
buffered!(GetQueuedCompletionStatusEx_, "kernel32.dll", "GetQueuedCompletionStatusEx",
    (port: H, entries: P, count: u32, n: *mut u32, ms: u32, alertable: BOOL) -> BOOL, |r| r == 0, [(entries, count as usize * 32)]);
buffered!(recv_, "ws2_32.dll", "recv", (s: usize, buf: P, len: i32, flags: i32) -> i32, |r| r < 0, [(buf, len.max(0))]);
buffered!(recvfrom_, "ws2_32.dll", "recvfrom", (s: usize, buf: P, len: i32, flags: i32, from: P, from_len: *mut i32) -> i32,
    |r| r < 0, [(buf, len.max(0))]);
buffered!(send_, "ws2_32.dll", "send", (s: usize, buf: P, len: i32, flags: i32) -> i32, |r| r < 0, [(buf, len.max(0))]);

/// The pieces of a `WSABUF` array (length, then pointer).
pub(crate) fn commit_wsabufs(buffers: *const c_void, count: u32) {
    if REGIONS.load(Relaxed) == 0 || buffers.is_null() {
        return;
    }
    for i in 0..count as usize {
        // SAFETY: the title passes `count` entries of 16 bytes.
        let (len, at) = unsafe { (buffers.cast::<u8>().add(16 * i).cast::<u32>().read(), buffers.cast::<u8>().add(16 * i + 8).cast::<usize>().read()) };
        commit_range(at, len as usize);
    }
}

extern "system" fn WSARecv_(s: usize, buffers: *const c_void, count: u32, n: *mut u32, flags: *mut u32, ov: P, done: P) -> i32 {
    commit_wsabufs(buffers, count);
    host!("ws2_32.dll", "WSARecv": extern "system" fn(usize, *const c_void, u32, *mut u32, *mut u32, P, P) -> i32)(s, buffers, count, n, flags, ov, done)
}

extern "system" fn WSARecvFrom_(
    s: usize,
    buffers: *const c_void,
    count: u32,
    n: *mut u32,
    flags: *mut u32,
    from: P,
    from_len: *mut i32,
    ov: P,
    done: P,
) -> i32 {
    commit_wsabufs(buffers, count);
    host!("ws2_32.dll", "WSARecvFrom": extern "system" fn(usize, *const c_void, u32, *mut u32, *mut u32, P, *mut i32, P, P) -> i32)(
        s, buffers, count, n, flags, from, from_len, ov, done,
    )
}

extern "system" fn WSASend_(s: usize, buffers: *const c_void, count: u32, n: *mut u32, flags: u32, ov: P, done: P) -> i32 {
    commit_wsabufs(buffers, count);
    host!("ws2_32.dll", "WSASend": extern "system" fn(usize, *const c_void, u32, *mut u32, u32, P, P) -> i32)(s, buffers, count, n, flags, ov, done)
}

/// `ReadFileScatter`/`WriteFileGather`: an array of page pointers, one per
/// system page of `len`.
fn commit_segments(segments: *const u64, len: u32) {
    for i in 0..(len as usize).div_ceil(PAGE) {
        // SAFETY: the title passes one entry per page of the length.
        commit_range(unsafe { segments.add(i).read() } as usize, PAGE);
    }
}

extern "system" fn ReadFileScatter_(f: H, segments: *const u64, len: u32, reserved: *mut u32, ov: P) -> BOOL {
    commit_segments(segments, len);
    host!("kernel32.dll", "ReadFileScatter": extern "system" fn(H, *const u64, u32, *mut u32, P) -> BOOL)(f, segments, len, reserved, ov)
}

extern "system" fn WriteFileGather_(f: H, segments: *const u64, len: u32, reserved: *mut u32, ov: P) -> BOOL {
    commit_segments(segments, len);
    host!("kernel32.dll", "WriteFileGather": extern "system" fn(H, *const u64, u32, *mut u32, P) -> BOOL)(f, segments, len, reserved, ov)
}

// The CRT's own reads go to the kernel with the caller's buffer.
extern "C" fn _read_(fd: i32, buf: *mut c_void, len: u32) -> i32 {
    commit_range(buf as usize, len as usize);
    host!("ucrtbase.dll", "_read": extern "C" fn(i32, *mut c_void, u32) -> i32)(fd, buf, len)
}

extern "C" fn _fread_nolock_(buf: *mut c_void, size: usize, count: usize, stream: P) -> usize {
    commit_range(buf as usize, size.saturating_mul(count));
    host!("ucrtbase.dll", "_fread_nolock": extern "C" fn(*mut c_void, usize, usize, P) -> usize)(buf, size, count, stream)
}

extern "C" fn fread_s_(buf: *mut c_void, room: usize, size: usize, count: usize, stream: P) -> usize {
    commit_range(buf as usize, room.min(size.saturating_mul(count)));
    host!("ucrtbase.dll", "fread_s": extern "C" fn(*mut c_void, usize, usize, usize, P) -> usize)(buf, room, size, count, stream)
}

/// The wrappers, for `modules::all` while the switch is on.
pub(crate) fn module() -> HleModule {
    let e = |name: &'static str, address: usize| HleExport { name, address };
    HleModule {
        name: "xmem-lazy",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-memory-*",
            "api-ms-win-core-file-*",
            "api-ms-win-core-io-*",
            "ws2_32.dll",
            "ucrtbase.dll",
            "api-ms-win-crt-stdio-*",
        ],
        exports: vec![
            e("VirtualQuery", VirtualQuery_ as *const () as usize),
            e("VirtualQueryEx", VirtualQueryEx_ as *const () as usize),
            e("VirtualProtect", VirtualProtect_ as *const () as usize),
            e("VirtualLock", VirtualLock_ as *const () as usize),
            e("VirtualAlloc", VirtualAlloc_ as *const () as usize),
            e("ReadFileEx", ReadFileEx_ as *const () as usize),
            e("ReadFileScatter", ReadFileScatter_ as *const () as usize),
            e("WriteFile", WriteFile_ as *const () as usize),
            e("WriteFileEx", WriteFileEx_ as *const () as usize),
            e("WriteFileGather", WriteFileGather_ as *const () as usize),
            e("DeviceIoControl", DeviceIoControl_ as *const () as usize),
            e("GetFileInformationByHandleEx", GetFileInformationByHandleEx_ as *const () as usize),
            e("ReadDirectoryChangesW", ReadDirectoryChangesW_ as *const () as usize),
            e("GetQueuedCompletionStatusEx", GetQueuedCompletionStatusEx_ as *const () as usize),
            e("recv", recv_ as *const () as usize),
            e("recvfrom", recvfrom_ as *const () as usize),
            e("send", send_ as *const () as usize),
            e("WSARecv", WSARecv_ as *const () as usize),
            e("WSARecvFrom", WSARecvFrom_ as *const () as usize),
            e("WSASend", WSASend_ as *const () as usize),
            e("_read", _read_ as *const () as usize),
            e("_fread_nolock", _fread_nolock_ as *const () as usize),
            e("fread_s", fread_s_ as *const () as usize),
        ],
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::modules::xmem::{XMemVirtualAlloc, XMemVirtualQuery, BasicInformation};
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEM_RELEASE};

    const SIZE: usize = 64 * MIB;

    /// A lazy region of `SIZE` bytes, read-write, made on this thread with
    /// the switch on.
    fn lazy_region() -> usize {
        FORCED.with(|f| f.set(true));
        let at = XMemVirtualAlloc(std::ptr::null_mut(), SIZE, MEM_COMMIT | MEM_RESERVE, 0, PAGE_READWRITE) as usize;
        FORCED.with(|f| f.set(false));
        assert_ne!(at, 0);
        assert!(find(at).is_some(), "made lazy");
        at
    }

    fn state(at: usize) -> u32 {
        query(at).expect("asked").State
    }

    fn free(at: usize) {
        assert_ne!(super::super::title_virtual_free(at as *mut c_void, 0, MEM_RELEASE), 0);
    }

    #[test]
    fn lazy_touch_commits_the_chunk_and_reads_zero() {
        let at = lazy_region();
        let p = at + 10 * MIB + 5;
        assert_eq!(state(p), MEM_RESERVE);
        // SAFETY: a lazy region of ours: the handler commits on the read.
        assert_eq!(unsafe { (p as *const u8).read_volatile() }, 0);
        assert_eq!(state(p), MEM_COMMIT);
        let (from, to) = chunk_around(p, at, at + SIZE);
        assert_eq!((state(from), state(to - 1)), (MEM_COMMIT, MEM_COMMIT));
        // SAFETY: as above, committed now.
        unsafe { (p as *mut u8).write_volatile(7) };
        // Another chunk is not.
        assert_eq!(state(at + 40 * MIB), MEM_RESERVE);
        // A write first, anywhere: committed, zero around it.
        let q = at + 41 * MIB + 3;
        // SAFETY: as above.
        unsafe { (q as *mut u64).write_unaligned(0x1234) };
        // SAFETY: as above.
        assert_eq!(unsafe { ((q + 8) as *const u64).read_unaligned() }, 0);
        free(at);
    }

    /// The reservation carries the write watch: pages committed later are
    /// watched, and told as a region committed at the call tells them (the
    /// host counts a page's first touch, a read too, as a write: a
    /// demand-zero page is made dirty; so does a region committed whole).
    #[test]
    fn lazy_chunks_committed_later_are_write_watched() {
        use windows_sys::Win32::System::Memory::GetWriteWatch;
        const WRITE_WATCH_FLAG_RESET: u32 = 1;
        let watched = |at: usize| {
            let mut pages = vec![std::ptr::null_mut::<c_void>(); 64];
            let (mut n, mut granularity) = (pages.len(), 0u32);
            // SAFETY: our region; room for `n` addresses.
            let r = unsafe {
                GetWriteWatch(WRITE_WATCH_FLAG_RESET, at as *const c_void, SIZE, pages.as_mut_ptr(), &mut n, &mut granularity)
            };
            assert_eq!(r, 0);
            pages[..n].iter().map(|&p| p as usize - at).collect::<Vec<_>>()
        };
        let touch = |at: usize| {
            watched(at);
            // SAFETY: inside a region of ours, lazy or committed.
            unsafe { ((at + 12 * MIB + 100) as *mut u8).write_volatile(1) };
            // SAFETY: as above: read only.
            let _ = unsafe { ((at + 44 * MIB) as *const u8).read_volatile() };
            // SAFETY: as above: read and written back, a page already told.
            unsafe { ((at + 12 * MIB + 200) as *mut u8).write_volatile(2) };
            let told = watched(at);
            // Nothing since.
            assert_eq!(watched(at), Vec::<usize>::new());
            told
        };
        let lazy = lazy_region();
        let told = touch(lazy);
        assert!(told.contains(&(12 * MIB)), "{told:x?}");
        let plain = XMemVirtualAlloc(std::ptr::null_mut(), SIZE, MEM_COMMIT | MEM_RESERVE, 0, PAGE_READWRITE) as usize;
        assert!(find(plain).is_none());
        assert_eq!(touch(plain), told, "as committed at the call");
        free(lazy);
        free(plain);
    }

    #[test]
    fn lazy_threads_racing_on_one_chunk_lose_nothing() {
        let at = lazy_region();
        let base = at + 20 * MIB;
        const THREADS: usize = 8;
        let barrier = std::sync::Barrier::new(THREADS);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let barrier = &barrier;
                s.spawn(move || {
                    barrier.wait();
                    for k in 0..256 {
                        let slot = (base + (k * THREADS + t) * 64) as *mut u64;
                        // SAFETY: inside the lazy region.
                        unsafe { slot.write_volatile((t * 1000 + k) as u64) };
                    }
                });
            }
        });
        for t in 0..THREADS {
            for k in 0..256 {
                // SAFETY: as above.
                let v = unsafe { ((base + (k * THREADS + t) * 64) as *const u64).read_volatile() };
                assert_eq!(v, (t * 1000 + k) as u64, "a commit by another thread zeroed a write");
            }
        }
        free(at);
    }

    #[test]
    fn lazy_kernel_reads_need_the_range_committed_first() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_NOACCESS, GetLastError};
        let path = std::env::temp_dir().join(format!("victory-lazy-{}.bin", std::process::id()));
        let bytes: Vec<u8> = (0..MIB).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::File::create(&path).unwrap().write_all(&bytes).unwrap();
        let at = lazy_region();
        let read = |to: usize, ours: bool| {
            let file = std::fs::File::open(&path).unwrap();
            let mut n = 0u32;
            let len = MIB as u32;
            let ok = if ours {
                crate::modules::files::ReadFile(file.as_raw_handle(), to as *mut u8, len, &mut n, std::ptr::null_mut())
            } else {
                // SAFETY: a file of ours, a reserved destination.
                unsafe {
                    windows_sys::Win32::Storage::FileSystem::ReadFile(file.as_raw_handle(), to as *mut u8, len, &mut n, std::ptr::null_mut())
                }
            };
            // SAFETY: plain call.
            (ok != 0, n, unsafe { GetLastError() })
        };
        // The host's own call into a reserved page fails: what the wrappers are for.
        let to = at + 30 * MIB;
        let (ok, _, error) = read(to, false);
        assert!(!ok && error == ERROR_NOACCESS, "{ok} {error}");
        // Ours commits first.
        let to = at + 50 * MIB + 4096;
        let (ok, n, _) = read(to, true);
        assert!(ok && n == MIB as u32, "{ok} {n}");
        // SAFETY: committed and written by the read.
        assert_eq!(unsafe { std::slice::from_raw_parts(to as *const u8, MIB) }, &bytes[..]);
        // And commit_range by hand, for the host's call.
        let to = at + 60 * MIB;
        assert!(commit_range(to, MIB));
        assert!(read(to, false).0);
        assert!(!commit_range(to, MIB), "nothing left to commit");
        free(at);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lazy_regions_are_told_committed_to_the_title() {
        let at = lazy_region();
        let p = at + 33 * MIB;
        assert_eq!(state(p), MEM_RESERVE);
        // SAFETY: plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        assert_ne!(VirtualQuery_(p as *const c_void, &mut info, size_of_val(&info)), 0);
        assert_eq!((info.State, info.Protect), (MEM_COMMIT, PAGE_READWRITE));
        assert!(info.BaseAddress as usize + info.RegionSize <= at + SIZE);
        // SAFETY: plain data.
        let mut x: BasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: a pseudo handle.
        let process = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, p as *const c_void, &mut x), 1);
        assert_eq!(x.host.State, MEM_COMMIT);
        assert_eq!(x.flags, super::super::GRAPHICS);
        // Nothing was committed by asking.
        assert_eq!(state(p), MEM_RESERVE);
        // VirtualProtect of untouched pages works, as on committed memory.
        let mut old = 0;
        assert_ne!(VirtualProtect_(p as *const c_void, 2 * MIB, windows_sys::Win32::System::Memory::PAGE_READONLY, &mut old), 0);
        assert_eq!(query(p).unwrap().Protect, windows_sys::Win32::System::Memory::PAGE_READONLY);
        // A write there now is the title's own fault, not committed over.
        assert!(!allowed(p, 1));
        free(at);
    }

    #[test]
    fn lazy_region_half_touched_is_freed() {
        let at = lazy_region();
        for k in (0..SIZE / 2).step_by(64 << 10) {
            // SAFETY: inside the lazy region.
            unsafe { ((at + k) as *mut u8).write_volatile(1) };
        }
        assert_eq!(state(at + SIZE / 2 - 1), MEM_COMMIT);
        assert_eq!(state(at + SIZE / 2 + chunk()), MEM_RESERVE);
        free(at);
        assert!(find(at).is_none());
        assert_eq!(state(at), MEM_FREE);
        assert!(!commit_range(at, SIZE));
    }

    #[test]
    fn lazy_leaves_a_region_under_the_minimum_alone() {
        FORCED.with(|f| f.set(true));
        let size = min_bytes() / 2;
        let at = XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_COMMIT | MEM_RESERVE, 0, PAGE_READWRITE) as usize;
        FORCED.with(|f| f.set(false));
        assert_ne!(at, 0);
        assert!(find(at).is_none());
        assert_eq!((state(at), state(at + size - 1)), (MEM_COMMIT, MEM_COMMIT));
        free(at);
    }
}
