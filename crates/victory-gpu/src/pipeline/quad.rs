//! The console's quad sample mask: `OMSetSampleMaskX` on the console's
//! command list (slot 142), as the console SDK reference describes it
//! (`ID3D12GraphicsCommandList6::OMSetSampleMaskX`; declared in `d3d12_xs.h`).
//! Read there:
//!
//! - 64 bits, 16 per pixel of a 2x2 quad: one sample enable mask for each of
//!   the quad's four pixels. Which group is which pixel is not said; here
//!   group i is pixel (i & 1, i >> 1) ([`GROUP_OF_PIXEL`], the one place to
//!   change it). A mask that keeps two diagonal pixels (0xffff00000000ffff)
//!   is the same checkerboard in either order; one that keeps one or three
//!   pixels of four would be shifted by a pixel if the order were another.
//! - It overrides the pipeline's own sample mask (which is the same 32 bits
//!   for each of the four pixels) until the next SetPipelineState, which puts
//!   the pipeline's mask back: `crate::draw::State::set_pipeline` forgets it
//!   then, and a list's reset forgets it with all its state.
//! - It is a sample mask, so a pixel none of whose samples it enables is not
//!   covered: the pixel program does not run for it and nothing is written,
//!   depth and stencil included (whether depth-only draws are masked too is
//!   not said; a coverage mask would mask them).
//! - The quads are the rasterizer's, on even render-target coordinates
//!   (a hardware fact, not said there).
//!
//! The title uses it for its dithered fade between levels of detail: the
//! world's G-buffer draws keep one, two or three pixels of each quad (masks of
//! whole 16-bit groups). The host has no per-pixel mask on a target of one
//! sample, so behind `VICTORY_SAMPLE_MASK=1` (off unless set) a draw under a
//! mask that leaves pixels out runs a second host pipeline of its title
//! pipeline: the same state, the pixel shader translated with a discard in
//! front (`victory_shader::emit::translate_quad_masked`), told the four
//! pixels' bits per draw (`USER_QUAD_MASK`). Made by a worker the first time
//! a draw asks; until then that pipeline's draws go unmasked, as all did
//! before. A pipeline without a pixel shader (depth only) stays unmasked.
//! With several samples a pixel is drawn if its group enables any of the
//! target's samples; a group that enables some of them and not all is drawn
//! whole ("inexact" in the counts).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::Shader;
use super::host::HostPipeline;

/// Whether the quad sample mask is applied (`VICTORY_SAMPLE_MASK=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_SAMPLE_MASK").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "VICTORY_SAMPLE_MASK=1: draws under the title's quad sample mask (OMSetSampleMaskX) leave out the pixels of each 2x2 quad it leaves out"
            );
        }
        on
    })
}

/// The 16-bit group of the 64-bit mask that belongs to pixel p of a quad,
/// p = (x & 1) | (y & 1) << 1 (the order the translated discard uses).
pub(crate) const GROUP_OF_PIXEL: [u32; 4] = [0, 1, 2, 3];

/// The four pixels' bits for the translated discard (bit p: pixel p drawn)
/// of `mask` on a target of `samples` samples, and whether that is exact
/// (each group enables all of the target's samples or none). Pure.
pub(crate) fn pixels(mask: u64, samples: u32) -> (u32, bool) {
    let samples = samples.clamp(1, 16);
    let all = (1u64 << samples) - 1;
    let mut bits = 0;
    let mut exact = true;
    for (p, &group) in GROUP_OF_PIXEL.iter().enumerate() {
        let enabled = mask >> (16 * group) & all;
        if enabled != 0 {
            bits |= 1 << p;
        }
        exact &= enabled == 0 || enabled == all;
    }
    (bits, exact)
}

/// What a draw under a mask that leaves pixels out gets.
pub(crate) enum Variant<'a> {
    /// The second pipeline.
    Masked(&'a HostPipeline),
    /// Being made: unmasked for now.
    NotReady,
    /// No pixel shader (depth only): unmasked.
    NoPixel,
    /// Its shader did not translate in the mask's form or the host refused
    /// the pipeline: unmasked.
    Failed,
}

/// Since the start: draws masked, by the pixels of four drawn (0 to 3);
/// unmasked because the second pipeline was being made, because there is no
/// pixel shader, because it was not made; masked inexactly (several samples);
/// second pipelines made, refused.
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const MASKED: usize = 0;
const NOT_READY: usize = 4;
const NO_PIXEL: usize = 5;
const FAILED: usize = 6;
const INEXACT: usize = 7;
const MADE: usize = 8;
const REFUSED: usize = 9;

/// Counts a draw under a mask that is not all ones: masked with `bits`
/// ([`pixels`]), or left unmasked for `variant`'s reason; `None`, a mask
/// that leaves no pixel out (only counted if inexact).
pub(crate) fn counted(variant: Option<&Variant>, bits: u32, exact: bool) {
    let at = match variant {
        Some(Variant::Masked(_)) => Some(MASKED + (bits.count_ones() as usize).min(3)),
        Some(Variant::NotReady) => Some(NOT_READY),
        Some(Variant::NoPixel) => Some(NO_PIXEL),
        Some(Variant::Failed) => Some(FAILED),
        None => None,
    };
    if let Some(at) = at {
        COUNTS[at].fetch_add(1, Relaxed);
    }
    if !exact {
        COUNTS[INEXACT].fetch_add(1, Relaxed);
    }
}

/// A second pipeline was made (or refused), by a worker.
pub(super) fn made(made: bool, shaders: &[std::sync::Arc<Shader>]) {
    COUNTS[if made { MADE } else { REFUSED }].fetch_add(1, Relaxed);
    if !made {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 8 {
            tracing::warn!(?shaders, "no quad sample mask pipeline: its draws stay unmasked");
        }
    }
}

/// Every 10 s while they change, with the switch on: the counts above
/// (`crate::list::sample_mask_line`, from the thread of the frame lines).
pub(crate) fn line() {
    static LAST: std::sync::Mutex<Option<(std::time::Instant, [u64; 10])>> = std::sync::Mutex::new(None);
    if !on() {
        return;
    }
    let now: [u64; 10] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref().is_some_and(|(at, was)| at.elapsed() < std::time::Duration::from_secs(10) || *was == now) {
        return;
    }
    if now.iter().all(|&n| n == 0) {
        return;
    }
    *last = Some((std::time::Instant::now(), now));
    tracing::info!(
        "quad sample mask (VICTORY_SAMPLE_MASK=1), since the start: draws masked {} (pixels of four drawn: 0 {}, 1 {}, 2 {}, 3 {}); \
         unmasked {} while its pipeline was being made, {} without a pixel shader, {} whose pipeline was not made; {} inexact \
         (a pixel's group enables some of the target's samples); pipelines made {}, refused {}",
        now[MASKED..NOT_READY].iter().sum::<u64>(),
        now[MASKED],
        now[MASKED + 1],
        now[MASKED + 2],
        now[MASKED + 3],
        now[NOT_READY],
        now[NO_PIXEL],
        now[FAILED],
        now[INEXACT],
        now[MADE],
        now[REFUSED],
    );
}

#[cfg(test)]
mod tests {
    use super::pixels;

    /// The title's masks, whole groups, on a target of one sample and of four.
    #[test]
    fn the_titles_masks_keep_whole_pixels_of_each_quad() {
        assert_eq!(pixels(u64::MAX, 1), (0b1111, true));
        assert_eq!(pixels(0xffff, 1), (0b0001, true));
        assert_eq!(pixels(0xffff_0000, 1), (0b0010, true));
        assert_eq!(pixels(0xffff_0000_0000, 1), (0b0100, true));
        assert_eq!(pixels(0xffff_0000_0000_0000, 1), (0b1000, true));
        assert_eq!(pixels(0xffff_0000_0000_ffff, 1), (0b1001, true), "a checkerboard");
        assert_eq!(pixels(0xffff_ffff_0000_ffff, 1), (0b1101, true));
        assert_eq!(pixels(0xffff_ffff_ffff_0000, 1), (0b1110, true));
        assert_eq!(pixels(0x0000_ffff_ffff_0000, 1), (0b0110, true));
        assert_eq!(pixels(0xffff_ffff_0000, 4), (0b0110, true));
        assert_eq!(pixels(0, 1), (0, true));
        // Some of a pixel's samples: drawn whole, inexactly; with one sample
        // only bit 0 of each group counts.
        assert_eq!(pixels(0x0003_0001, 4), (0b0011, false));
        assert_eq!(pixels(0x0002_0001, 1), (0b0001, true));
        assert_eq!(pixels(u64::MAX, 16), (0b1111, true));
    }
}
