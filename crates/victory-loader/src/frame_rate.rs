//! The title's frame rate (`VICTORY_FRAME_INTERVAL_MS`, off without it): the
//! rate the game asks for is a setting of its own, and two
//! places in its code are changed at load to read another.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//!
//! - Its graphics settings hold a frame rate (+0x210 of the settings object,
//!   30 on Series X). Two functions that apply the settings, +0x1e0fb30 and
//!   +0x22434a0, turn it into a frame time: `frame_us = 1e6 /
//!   clamp(rate)`, 0 and 1000 or more being 1000 (the code's "no limit"),
//!   stored at +0x98f84ac.
//! - +0x247ab10 sets the frame interval from it: the display's rate is 60,
//!   or 120 if its mode list (the output's `GetDisplayModeList`) has a
//!   120 Hz mode (+0x2481ca0); the divisor is `min(display / rate, 4)`, or
//!   1 for a rate above the display's; the interval is a table at
//!   +0x61ece60 (`[16667, 16667, 33333, 50000, 66667]` at 60 Hz, `[8333,
//!   8333, 16667, 25000, 33333]` at 120 Hz) and goes to
//!   `SetFrameIntervalX` (device +0x270), with `ScheduleFrameEventX`
//!   (+0x278) after it. At 30 and 60 Hz: 33,333 us, the flat 33.3 ms of the
//!   menus and videos.
//! - +0x120530, once a flag (+0x7453ec9, set by +0x21b77c0) is up, is a
//!   limiter of its own on `QueryPerformanceCounter`: it waits until
//!   `1000 / trunc(1e6 / frame_us)` ms have passed since the last frame.
//! - +0x3eaf5d0 hands `1e6 / frame_us` to scripts, and +0x234490 scales
//!   per-frame amounts by it (1.0 below 60 except 0.7 at 40, 0.5 from 60).
//!
//! - The simulation: +0x22264d0 hands each of its timers the real time
//!   since the last frame (`QueryPerformanceCounter`); +0x2226040 makes the
//!   step of it, at most 1/15 s and at least `1 / rate` (+0x6849844, made
//!   at +0x22435de and +0x2241190 from +0x2241fd0, which reads the same
//!   setting). So at 30 every frame shorter than 33.3 ms still moves game
//!   time 33.3 ms: a fixed 30 Hz step for fast frames, delta time for slow
//!   ones.
//!
//! So reporting a 120 Hz display alone changes nothing at 30 (divisor 4,
//! 33,333 us). Here the two loads of the setting (`mov eax, [reg+210h]`)
//! become `mov eax, rate ; nop`, so the title's frame time, interval and
//! own limiter follow the rate asked for, and +0x2241fd0 returns the rate
//! too (1000 for no limit), so the shortest step follows; the setting
//! itself is left as it is. Each site's bytes, from the load to the store of the frame time, are
//! compared before anything is written, by their length and BLAKE3 hash (no
//! bytes of the title are kept here); a site whose bytes differ is left alone
//! and said so (another build of the title).

/// The switch: the interval in milliseconds our frame clock ticks at
/// (`victory-gpu`'s `frame`), 0 for no wait at all. `None` if unset or
/// malformed (said why).
pub fn asked_interval_ms() -> Option<f64> {
    let spec = std::env::var("VICTORY_FRAME_INTERVAL_MS").ok()?;
    let ms = parse_interval_ms(&spec);
    if ms.is_none() {
        eprintln!("VIctory: VICTORY_FRAME_INTERVAL_MS={spec}: expected milliseconds from 0 (no wait) to 1000");
    }
    ms
}

/// `16.667` â†’ 16.667; 0 is allowed (no wait), more than a second is not.
pub fn parse_interval_ms(spec: &str) -> Option<f64> {
    spec.trim().parse::<f64>().ok().filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))
}

/// The frame rate the title is given for an interval: `1000 / ms` rounded
/// (16.667 â†’ 60, 8.333 â†’ 120, 33.333 â†’ 30), 0 for no wait (the title's own
/// "no limit"). `VICTORY_TITLE_FPS=<rate>` gives it outright, `off` leaves the
/// title as it is (only our clock changes).
pub fn title_rate(interval_ms: f64, title_fps: Option<&str>) -> Option<u32> {
    match title_fps.map(str::trim) {
        Some("off") => None,
        Some(rate) => rate.parse::<u32>().ok().filter(|r| *r <= 1000),
        None if interval_ms <= 0.0 => Some(0),
        None => Some(((1000.0 / interval_ms).round() as u32).clamp(1, 1000)),
    }
}

/// The frame time the title derives from a rate, in microseconds, as its
/// code computes it (single-precision division, truncated).
pub fn title_frame_us(rate: u32) -> u32 {
    let clamped = if rate == 0 || rate >= 1000 { 1000 } else { rate };
    (1_000_000.0_f32 / clamped as f32) as u32
}

/// The interval the title then asks for (`SetFrameIntervalX`), in
/// microseconds, on a display of 60 Hz (or 120 Hz).
pub fn title_interval_us(rate: u32, display_120: bool) -> u32 {
    const TABLE: [[u32; 5]; 2] = [[16667, 16667, 33333, 50000, 66667], [8333, 8333, 16667, 25000, 33333]];
    let fps = (1_000_000.0_f32 / title_frame_us(rate) as f32) as u32 & 0xffff;
    let display = if display_120 { 120 } else { 60 };
    let index = if fps <= display { (display / fps.max(1)).min(4) } else { 1 };
    TABLE[usize::from(display_120)][index as usize]
}

/// A read of the setting to change: its offset in the image, what it is,
/// and the length and BLAKE3 hash (hex) of the bytes there, compared first;
/// the replacement goes at the start.
pub struct Site {
    pub at: usize,
    pub kind: Kind,
    pub len: usize,
    pub hash: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `mov eax, [reg+210h]` before the frame time is made of it: becomes
    /// `mov eax, rate ; nop` (6 bytes).
    Load,
    /// +0x2241fd0, the rate the timers' shortest step is made of (`1 /
    /// rate`, +0x6849844): `cmp dword [rax+210h], 0` becomes `mov eax, rate
    /// ; jmp` to its `vcvtsi2ss` (7 bytes). Left as it was, the timers step at
    /// least 1/30 s however short the frame: at 60 frames a second the game
    /// ran at twice its speed (run fps-1, menus). For no limit, 1000.
    SimRate,
}

/// The three reads (game_scarlett_master.exe 1.0.2.1, image offsets).
pub const SITES: [Site; 3] = [
    // +0x1e0fb30: mov eax, [rdi+210h] ... mov [+0x98f84ac], eax
    Site {
        at: 0x1e0fc62,
        kind: Kind::Load,
        len: 56,
        hash: "cd1788fdbef9991dd4f69d96f68c438bd9b739b149e532c4839db140f95ad6e7",
    },
    // +0x22434a0: mov eax, [rsi+210h] ... mov [+0x98f84ac], eax
    Site {
        at: 0x224359a,
        kind: Kind::Load,
        len: 58,
        hash: "dbf806417dd47b8d671825844b93516843e04d5c43cc3bc157cd473d9b905e50",
    },
    // +0x2241fd0: cmp dword [rax+210h], 0 ; je ; call ; mov eax, [rax+210h] ; vcvtsi2ss xmm0, xmm0, rax
    Site {
        at: 0x2241fdb,
        kind: Kind::SimRate,
        len: 25,
        hash: "8f23569c5501b2bf3c68aab953ce563647a47e6d2c872e4273b51a9d7f2365f1",
    },
];

/// The simulation's longest step (`VICTORY_SIM_STEP_MAX_MS`, off without
/// it): +0x2226040 makes the step of the real time since the last frame,
/// `min(1/15 s, time)`, then at least `1 / rate` (above). Below 15 frames a
/// second every frame moves game time 66.7 ms however long it took: at 11
/// frames a second (90 ms each) the game runs at three quarters of its
/// speed, a jump is slow, and a frame of 200 ms moves it a third of that.
/// The console never draws that slowly; the PC here does in the open world.
///
/// The bound is one load, `vmovss xmm3, [rip+disp]` at +0x2226045 (8
/// bytes, its 32-bit displacement at +0x2226049), of a float 1/15 in the
/// title's read-only data, and both of the function's branches take
/// `vminss` of it. Its displacement is pointed at another float of that
/// data that holds the bound asked for ([`STEP_MAX_MS`]: values the
/// title's read-only data holds), so no code moves and no title data is
/// written. The function's first 24 bytes, from `test r9b, r9b` to the
/// first `vminss`, are compared first (length and BLAKE3, as [`SITES`]).
pub const STEP_SITE: Site = Site {
    at: 0x2226040,
    kind: Kind::Load,
    len: 0x18,
    hash: "43add51eaa9b26714baa8bf079361c2996bdf19c14ce9bcf2ce3b40854eba695",
};
/// The displacement of the load of the bound, and the end of that load
/// (what a rip-relative displacement counts from).
const STEP_DISP_AT: usize = 0x2226049;
const STEP_LOAD_END: usize = 0x222604d;
/// Bounds the switch takes, in milliseconds: 1/10 to 1/4 s, the floats the
/// title's read-only data holds (game time keeps up down to 10, 8, 6.7, 5
/// and 4 frames a second).
pub const STEP_MAX_MS: [u32; 5] = [100, 125, 150, 200, 250];

/// `VICTORY_SIM_STEP_MAX_MS`: the simulation's longest step in ms, one of
/// [`STEP_MAX_MS`]; `None` unset, 0, `off` or another value (said why).
pub fn asked_step_max_ms() -> Option<u32> {
    let spec = std::env::var("VICTORY_SIM_STEP_MAX_MS").ok()?;
    let ms = parse_step_max_ms(&spec);
    if ms.is_none() && !matches!(spec.trim(), "" | "0" | "off") {
        eprintln!("VIctory: VICTORY_SIM_STEP_MAX_MS={spec}: expected one of {STEP_MAX_MS:?} (ms), or off");
    }
    ms
}

/// `125` gives 125; only the bounds of [`STEP_MAX_MS`].
pub fn parse_step_max_ms(spec: &str) -> Option<u32> {
    spec.trim().parse::<u32>().ok().filter(|ms| STEP_MAX_MS.contains(ms))
}

/// The 32-bit displacement that makes a load ending at `load_end` read
/// `target` (both image offsets).
pub fn rip_disp(load_end: usize, target: usize) -> Option<i32> {
    i32::try_from(target as i64 - load_end as i64).ok()
}

/// The image offset of the first 4-aligned float `value` in the section
/// named `.rdata` of the image mapped at `base` (`size` bytes).
///
/// # Safety
/// `base` is a mapped PE image of `size` bytes, its headers readable.
#[cfg(windows)]
pub unsafe fn find_rdata_f32(base: usize, size: usize, value: f32) -> Option<usize> {
    // SAFETY: the headers and sections of the mapped image (the caller's
    // promise); every offset is checked against `size` first.
    unsafe {
        let read_u32 = |at: usize| (at + 4 <= size).then(|| ((base + at) as *const u32).read_unaligned());
        let read_u16 = |at: usize| (at + 2 <= size).then(|| ((base + at) as *const u16).read_unaligned());
        let pe = read_u32(0x3c)? as usize;
        let sections = usize::from(read_u16(pe + 6)?);
        let table = pe + 24 + usize::from(read_u16(pe + 20)?);
        let want = value.to_le_bytes();
        for n in 0..sections {
            let header = table + 40 * n;
            if header + 40 > size {
                return None;
            }
            let name = std::slice::from_raw_parts((base + header) as *const u8, 8);
            if name != b".rdata\0\0" {
                continue;
            }
            let (vsize, va) = (read_u32(header + 8)? as usize, read_u32(header + 12)? as usize);
            let end = va.checked_add(vsize)?.min(size);
            let mut at = va.next_multiple_of(4);
            while at + 4 <= end {
                if std::slice::from_raw_parts((base + at) as *const u8, 4) == want {
                    return Some(at);
                }
                at += 4;
            }
        }
        None
    }
}

/// Makes the simulation's longest step `ms` ([`STEP_SITE`]).
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_step_max(base: usize, size: usize, ms: u32) -> Patched {
    // SAFETY: the caller's promise.
    let done = unsafe { point_step_max(base, size, ms, &STEP_SITE, STEP_DISP_AT, STEP_LOAD_END) };
    match done {
        Patched::Done => tracing::info!(ms, "game speed: the simulation's longest step is {ms} ms (was 66.7: slow motion below 15 fps) (VICTORY_SIM_STEP_MAX_MS)"),
        Patched::Differs => tracing::warn!("game speed: not patched, the title's bytes at +0x2226040 are not the ones expected (another build?)"),
        Patched::Failed(why) => tracing::warn!(why, "game speed: not patched"),
    }
    done
}

/// [`apply_step_max`] at a site given (the tests' images are not the
/// title's): the bytes of `site` are compared, then the displacement at
/// `disp_at` of the load ending at `load_end` is pointed at the float.
/// Nothing is written unless every check before it passed.
///
/// # Safety
/// As [`apply_step_max`].
#[cfg(windows)]
unsafe fn point_step_max(base: usize, size: usize, ms: u32, site: &Site, disp_at: usize, load_end: usize) -> Patched {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // The displacement must lie inside the bytes compared, or the check
    // would not cover what is written.
    if !(site.at <= disp_at && disp_at + 4 <= load_end && load_end <= site.at + site.len) {
        return Patched::Failed("the displacement is not inside the bytes compared");
    }
    (|| {
        if site.at.checked_add(site.len).is_none_or(|end| end > size) {
            return Patched::Failed("outside the image");
        }
        // SAFETY: inside the mapped image (checked above).
        let there = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.len) };
        if blake3::hash(there).to_hex().as_str() != site.hash {
            return Patched::Differs;
        }
        // SAFETY: the caller's promise.
        let Some(target) = (unsafe { find_rdata_f32(base, size, ms as f32 / 1000.0) }) else {
            return Patched::Failed("no such float in the title's read-only data");
        };
        let Some(disp) = rip_disp(load_end, target) else {
            return Patched::Failed("the float is out of a displacement's reach");
        };
        let at = base + disp_at;
        let code = disp.to_le_bytes();
        let mut old = 0;
        // SAFETY: the load's displacement, made writable for this and put
        // back; nothing runs it yet.
        unsafe {
            if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Patched::Failed("Windows would not make it writable");
            }
            std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
            VirtualProtect(at as *const _, code.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
        }
        Patched::Done
    })()
}

/// Title data worth seeing while it runs (`VICTORY_TIMER_LOG=1`): the frame
/// time (+0x98f84ac) and the limiter's flag (+0x7453ec9).
pub const FRAME_US: usize = 0x98f84ac;
pub const LIMITER_ON: usize = 0x7453ec9;
/// The title's timers (each set up at +0x22261a9 with a step of 0.05 s and
/// 50 ms): +0 and +4 times, +0xc the step in seconds, +0x10 in milliseconds.
pub const TIMERS: [usize; 7] = [0xa943788, 0x856c6b4, 0xabbef40, 0xa958358, 0xa958380, 0x74fa558, 0xa943768];

/// What goes at a site of `kind` for `rate`.
pub fn replacement(kind: Kind, rate: u32) -> Vec<u8> {
    match kind {
        // mov eax, rate ; nop
        Kind::Load => {
            let r = rate.to_le_bytes();
            vec![0xb8, r[0], r[1], r[2], r[3], 0x90]
        }
        // mov eax, rate ; jmp +13 (to the vcvtsi2ss, 20 bytes on)
        Kind::SimRate => {
            let r = (if rate == 0 { 1000 } else { rate }).to_le_bytes();
            vec![0xb8, r[0], r[1], r[2], r[3], 0xeb, 0x0d]
        }
    }
}

/// What became of a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    Failed(&'static str),
}

/// Makes each site of `sites` in the image of `size` bytes at `base` load
/// `rate`. What became of each, said in the log too.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, rate: u32, sites: &[Site]) -> Vec<Patched> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    sites
        .iter()
        .map(|site| {
            let code = replacement(site.kind, rate);
            let len = code.len();
            let done = (|| {
                if site.len < len || site.at.checked_add(site.len).is_none_or(|end| end > size) {
                    return Patched::Failed("outside the image");
                }
                let at = base + site.at;
                // SAFETY: inside the mapped image (checked above).
                let there = unsafe { std::slice::from_raw_parts(at as *const u8, site.len) };
                if blake3::hash(there).to_hex().as_str() != site.hash {
                    return Patched::Differs;
                }
                let mut old = 0;
                // SAFETY: the load's bytes, made writable for this and put
                // back; nothing runs them yet.
                unsafe {
                    if VirtualProtect(at as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                        return Patched::Failed("Windows would not make it writable");
                    }
                    std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, len);
                    VirtualProtect(at as *const _, len, old, &mut old);
                    FlushInstructionCache(GetCurrentProcess(), at as *const _, len);
                }
                Patched::Done
            })();
            let offset = format_args!("{:#x}", site.at);
            match done {
                Patched::Done => tracing::info!(site = %offset, kind = ?site.kind, rate, "frame rate: the title's read of its frame rate setting patched (VICTORY_FRAME_INTERVAL_MS)"),
                Patched::Differs => tracing::warn!(site = %offset, "frame rate: not patched, the title's bytes there are not the ones expected (another build?)"),
                Patched::Failed(why) => tracing::warn!(site = %offset, why, "frame rate: not patched"),
            }
            done
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_and_rates() {
        assert_eq!(parse_interval_ms("16.667"), Some(16.667));
        assert_eq!(parse_interval_ms(" 0 "), Some(0.0));
        assert_eq!(parse_interval_ms("-1"), None);
        assert_eq!(parse_interval_ms("fast"), None);
        assert_eq!(parse_interval_ms("1001"), None);
        assert_eq!(title_rate(16.667, None), Some(60));
        assert_eq!(title_rate(8.333, None), Some(120));
        assert_eq!(title_rate(33.333, None), Some(30));
        assert_eq!(title_rate(0.0, None), Some(0));
        assert_eq!(title_rate(0.5, None), Some(1000));
        assert_eq!(title_rate(16.667, Some("off")), None);
        assert_eq!(title_rate(0.0, Some("90")), Some(90));
        assert_eq!(title_rate(0.0, Some("lots")), None);
    }

    /// The title's own arithmetic: its 30 is the 33,333 us the log shows,
    /// on a 60 Hz display and on a 120 Hz one.
    #[test]
    fn the_titles_intervals() {
        assert_eq!(title_frame_us(30), 33333);
        assert_eq!(title_frame_us(60), 16666);
        assert_eq!(title_frame_us(0), 1000);
        assert_eq!(title_frame_us(5000), 1000);
        assert_eq!(title_interval_us(30, false), 33333);
        assert_eq!(title_interval_us(30, true), 33333);
        assert_eq!(title_interval_us(40, true), 25000);
        assert_eq!(title_interval_us(60, false), 16667);
        assert_eq!(title_interval_us(60, true), 16667);
        assert_eq!(title_interval_us(120, true), 8333);
        assert_eq!(title_interval_us(120, false), 16667);
        assert_eq!(title_interval_us(0, false), 16667);
        assert_eq!(title_interval_us(0, true), 8333);
        assert_eq!(title_interval_us(20, false), 50000);
    }


    #[test]
    fn the_step_bound_takes_only_floats_the_title_holds() {
        assert_eq!(parse_step_max_ms("125"), Some(125));
        assert_eq!(parse_step_max_ms(" 100 "), Some(100));
        assert_eq!(parse_step_max_ms("90"), None);
        assert_eq!(parse_step_max_ms("off"), None);
        assert_eq!(rip_disp(0x222604d, 0x615a6b8), Some(0x615a6b8 - 0x222604d));
        assert_eq!(rip_disp(0x222604d, 0x1000), Some(0x1000 - 0x222604d_i32));
        assert_eq!(rip_disp(0, 0x1_0000_0000), None);
        assert!(STEP_SITE.hash.len() == 64 && STEP_SITE.hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(STEP_SITE.at < STEP_DISP_AT && STEP_DISP_AT + 4 == STEP_LOAD_END);
        assert!(STEP_LOAD_END <= STEP_SITE.at + STEP_SITE.len, "the load is inside the bytes compared");
    }

    /// A made-up image: headers, a `.rdata` with the float, and one outside it.
    #[cfg(windows)]
    #[test]
    fn the_float_is_found_in_rdata_only() {
        let mut image = vec![0u8; 0x3000];
        image[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        image[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        image[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
        let table = 0x80 + 24 + 0xf0;
        let mut section = |n: usize, name: &[u8; 8], va: u32, size: u32| {
            let h = table + 40 * n;
            image[h..h + 8].copy_from_slice(name);
            image[h + 8..h + 12].copy_from_slice(&size.to_le_bytes());
            image[h + 12..h + 16].copy_from_slice(&va.to_le_bytes());
        };
        section(0, b".text\0\0\0", 0x1000, 0x1000);
        section(1, b".rdata\0\0", 0x2000, 0x1000);
        image[0x1100..0x1104].copy_from_slice(&0.125f32.to_le_bytes());
        image[0x2202..0x2206].copy_from_slice(&0.125f32.to_le_bytes());
        image[0x2400..0x2404].copy_from_slice(&0.125f32.to_le_bytes());
        // SAFETY: our own buffer, laid out as an image.
        unsafe {
            assert_eq!(find_rdata_f32(image.as_ptr() as usize, image.len(), 0.125), Some(0x2400));
            assert_eq!(find_rdata_f32(image.as_ptr() as usize, image.len(), 0.25), None);
        }
    }

    /// The write is gated: bytes that differ, a float the read-only data
    /// does not hold, or a displacement outside the bytes compared leave the
    /// image as it was; bytes as expected get the displacement to the float.
    #[cfg(windows)]
    #[test]
    fn the_step_bound_is_written_only_over_the_bytes_expected() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: fresh memory of our own, laid out as an image.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 0x3000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!base.is_null());
            let image = std::slice::from_raw_parts_mut(base, 0x3000);
            image[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            image[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
            image[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
            let table = 0x80 + 24 + 0xf0;
            for (n, name, va) in [(0, b".text\0\0\0", 0x1000u32), (1, b".rdata\0\0", 0x2000)] {
                let h = table + 40 * n;
                image[h..h + 8].copy_from_slice(name);
                image[h + 8..h + 12].copy_from_slice(&0x1000u32.to_le_bytes());
                image[h + 12..h + 16].copy_from_slice(&va.to_le_bytes());
            }
            image[0x2400..0x2404].copy_from_slice(&0.125f32.to_le_bytes());
            // A made-up site of 24 bytes; its load's displacement at +9, the
            // load ending at +13.
            let code: Vec<u8> = (0..24u8).map(|n| 0xc0 | (n & 0xf)).collect();
            image[0x1000..0x1018].copy_from_slice(&code);
            let site = Site { at: 0x1000, kind: Kind::Load, len: 24, hash: Box::leak(blake3::hash(&code).to_hex().to_string().into_boxed_str()) };
            let b = base as usize;
            // Read afresh after each write through the image's address.
            let code_now = || std::slice::from_raw_parts(base.add(0x1000), 24).to_vec();
            assert_eq!(point_step_max(b, 0x3000, 250, &site, 0x1009, 0x100d), Patched::Failed("no such float in the title's read-only data"));
            assert!(matches!(point_step_max(b, 0x3000, 125, &site, 0x1015, 0x1019), Patched::Failed(_)));
            let other = Site { hash: "00".repeat(32).leak(), ..site };
            assert_eq!(point_step_max(b, 0x3000, 125, &other, 0x1009, 0x100d), Patched::Differs);
            assert_eq!(code_now(), code, "nothing written by the refusals");
            assert_eq!(point_step_max(b, 0x3000, 125, &site, 0x1009, 0x100d), Patched::Done);
            let now = code_now();
            assert_eq!(now[9..13], (0x2400i32 - 0x100d).to_le_bytes());
            assert_eq!((&now[..9], &now[13..]), (&code[..9], &code[13..]));
            VirtualFree(base.cast(), 0, MEM_RELEASE);
        }
    }

    /// The title's own image (`VICTORY_TITLE_EXE=<game_scarlett_master.exe>`,
    /// 1.0.2.1): its bytes at [`STEP_SITE`] are the ones expected, and each
    /// bound of [`STEP_MAX_MS`] is found in its read-only data, outside the
    /// import table (which the loader writes) and within a displacement's
    /// reach of the load.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs the title's executable"]
    fn the_step_bound_is_found_in_the_titles_image() {
        let file = std::fs::read(std::env::var_os("VICTORY_TITLE_EXE").expect("VICTORY_TITLE_EXE")).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        let u16_at = |at: usize| usize::from(u16::from_le_bytes(file[at..at + 2].try_into().unwrap()));
        let pe = u32_at(0x3c);
        let optional = pe + 24;
        let mut image = vec![0u8; u32_at(optional + 56)];
        let headers = u32_at(optional + 60);
        image[..headers].copy_from_slice(&file[..headers]);
        let table = optional + u16_at(pe + 20);
        for n in 0..u16_at(pe + 6) {
            let h = table + 40 * n;
            let (va, raw_size, raw) = (u32_at(h + 12), u32_at(h + 16), u32_at(h + 20));
            image[va..va + raw_size].copy_from_slice(&file[raw..raw + raw_size]);
        }
        let there = &image[STEP_SITE.at..STEP_SITE.at + STEP_SITE.len];
        assert_eq!(blake3::hash(there).to_hex().as_str(), STEP_SITE.hash);
        let disp = i32::from_le_bytes(image[STEP_DISP_AT..STEP_LOAD_END].try_into().unwrap());
        let now = (STEP_LOAD_END as i64 + i64::from(disp)) as usize;
        assert_eq!(f32::from_le_bytes(image[now..now + 4].try_into().unwrap()), 1.0 / 15.0);
        let (iat, iat_size) = (u32_at(optional + 112 + 12 * 8), u32_at(optional + 112 + 12 * 8 + 4));
        for ms in STEP_MAX_MS {
            // SAFETY: our own buffer, laid out as the image.
            let at = unsafe { find_rdata_f32(image.as_ptr() as usize, image.len(), ms as f32 / 1000.0) }
                .unwrap_or_else(|| panic!("{ms} ms not found"));
            println!("{ms} ms at {at:#x} (the import table {iat:#x}+{iat_size:#x})");
            assert!(!(iat..iat + iat_size).contains(&at), "{ms} ms found in the import table");
            assert!(rip_disp(STEP_LOAD_END, at).is_some());
        }
    }

    #[test]
    fn the_replacements_load_the_rate_and_the_sites_are_hashes() {
        let code = replacement(Kind::SimRate, 60);
        assert_eq!(code.len() + usize::from(code[6]), 20, "the jump lands 20 bytes on (the title's vcvtsi2ss)");
        assert_eq!(replacement(Kind::Load, 60), [0xb8, 60, 0, 0, 0, 0x90]);
        assert_eq!(replacement(Kind::SimRate, 0)[1..5], 1000u32.to_le_bytes());
        for site in &SITES {
            assert!(site.hash.len() == 64 && site.hash.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(site.len >= replacement(site.kind, 60).len());
        }
    }

    #[cfg(windows)]
    #[test]
    fn sites_take_the_rate_and_others_are_left_alone() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        let site = |at: usize, kind: Kind, bytes: &[u8]| Site {
            at,
            kind,
            len: bytes.len(),
            hash: Box::leak(blake3::hash(bytes).to_hex().to_string().into_boxed_str()),
        };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let place = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!place.is_null());
            // Windows of bytes of our own (int3s): one as expected, one that differs.
            let bytes: Vec<u8> = (0..56).map(|n| if n % 7 == 0 { 0x90 } else { 0xcc }).collect();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.add(0x100), bytes.len());
            let mut other = bytes.clone();
            other[2] = 0x14;
            std::ptr::copy_nonoverlapping(other.as_ptr(), place.add(0x200), other.len());
            // The simulation's rate as a function: 20 bytes, then vcvtsi2ss
            // xmm0, xmm0, rax and ret; the replacement jumps over the 20.
            let mut sim = vec![0xcc_u8; 20];
            sim.extend([0xc4, 0xe1, 0xfa, 0x2a, 0xc0]);
            let mut f = sim.clone();
            f.push(0xc3);
            std::ptr::copy_nonoverlapping(f.as_ptr(), place.add(0x300), f.len());
            let mine = [
                site(0x100, Kind::Load, &bytes),
                Site { at: 0x200, ..site(0x200, Kind::Load, &bytes) },
                site(0x300, Kind::SimRate, &sim),
                site(0xfff0, Kind::Load, &bytes),
            ];
            let done = apply(place as usize, 0x10000, 60, &mine);
            assert_eq!(done[..3], [Patched::Done, Patched::Differs, Patched::Done]);
            assert!(matches!(done[3], Patched::Failed(_)));
            let after = std::slice::from_raw_parts(place.add(0x100), bytes.len());
            assert_eq!(after[..6], replacement(Kind::Load, 60)[..]);
            assert_eq!(after[6..], bytes[6..]);
            assert_eq!(std::slice::from_raw_parts(place.add(0x200), other.len()), &other[..]);
            let rate: extern "system" fn() -> f32 = std::mem::transmute(place.add(0x300));
            assert_eq!(rate(), 60.0);
            VirtualFree(place.cast(), 0, MEM_RELEASE);
        }
    }
}

