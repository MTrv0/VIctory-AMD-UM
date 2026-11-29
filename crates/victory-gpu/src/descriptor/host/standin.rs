//! The gray stand-in for a slot whose texture waits (`VICTORY_WAIT_STANDIN=1`;
//! off by default; A/B-able).
//!
//! A slot written outside a draw with a view whose texture has no host copy
//! yet, or that the slot cannot go on showing, waits until the texture pass
//! or a draw makes it ([`HostHeap::mirror`]). Meanwhile it was made null: read
//! as zeros, black with alpha 0, which is the black half of the pop-in while
//! the title streams. With the switch it shows the stand-in that the slots
//! shown after their upload show already ([`super::neutral_for`]: 1x1, gray,
//! or `VICTORY_NEUTRAL`'s colour), whether it showed a texture before or not.
//! The wait is the same; only what is seen meanwhile changes. From another
//! line's `VICTORY_WAIT_STANDIN` and `VICTORY_SHOWN_STANDIN` (its cc4c174 and
//! f422f20), for this one place where ours writes a null view.
//!
//! Null stays where zeros are what is read, or no gray is right ([`waits_gray`]).

use windows::Win32::Graphics::Dxgi::Common::*;

use super::{View, is_texture_view};

/// Whether a waiting slot shows the stand-in (`VICTORY_WAIT_STANDIN=1`; off:
/// a null view, as before).
fn wait_standin() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_WAIT_STANDIN") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAIT_STANDIN").is_some_and(|v| v == "1"))
}

/// Since the start: waiting slots given the stand-in, and those left null as
/// their view is of numbers.
pub(super) static GIVEN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The line for the 5 s lines, while the switch is on or gave any.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn line() -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    let [given, numbers] = GIVEN.each_ref().map(|n| n.load(Relaxed));
    (wait_standin() || given > 0).then(|| {
        format!(
            "slots written with a view whose texture waits, since the start (VICTORY_WAIT_STANDIN={}): {given} shown the stand-in \
             meanwhile (null if no gray texture has their shape), {numbers} left null as their view is of numbers",
            u8::from(wait_standin())
        )
    })
}

/// Whether a waiting slot of `view` shows the stand-in: a view of a texture
/// the title fills, of a picture's format. Not
/// - the title's own null view (resource 0): zeros are what it asked for;
/// - a view made before its texture has memory (address 0): the title writes
///   the slot again when it has some;
/// - a texture the host renders to or writes: what nothing was rendered into
///   reads as zeros, and passes that read their own last picture start from
///   that;
/// - a view of numbers ([`gray_fits`]): depths, heights, distances, integer
///   and signed formats stay zero, as they were.
///
/// (2D and 2D array views alone get it; [`super::neutral_for`] makes the
/// others null itself.)
pub(super) fn waits_gray(view: &View) -> bool {
    if !wait_standin() || !is_texture_view(view) {
        return false;
    }
    let (fills, format) = match view {
        View::Placed(_, _, desc) => (u64::from(desc[10]) | u64::from(desc[11]) << 32 != 0, desc[0]),
        View::Shader(0, _) | View::Shader(_, None) => (false, 0),
        View::Shader(resource, Some(desc)) => (crate::resource::title_fills(*resource as crate::object::This), desc[0]),
        _ => (false, 0),
    };
    let gray = fills && gray_fits(crate::resource::pc_format(format));
    GIVEN[usize::from(!gray && fills)].fetch_add(u64::from(fills), std::sync::atomic::Ordering::Relaxed);
    gray
}

/// Whether gray (0.5 in every channel) is a fair stand-in for a texture of
/// DXGI `format`: colour formats and the block-compressed ones. Not
/// - float and 16-bit normalized formats of one or two channels, and 32-bit
///   ones of more: heights, distances, depths, look-up tables, where 0.5 is a
///   value like any other (the depth pyramid's occlusion image is R32_FLOAT,
///   linear depths of 1 to 2,300);
/// - depth formats as they are read;
/// - signed formats: 0 is their middle (a flat normal), which the null view
///   gives;
/// - integer formats: read as numbers.
fn gray_fits(format: u32) -> bool {
    !matches!(
        DXGI_FORMAT(format as i32),
        DXGI_FORMAT_UNKNOWN
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32B32_FLOAT
            | DXGI_FORMAT_R32G32_FLOAT
            | DXGI_FORMAT_R32_FLOAT
            | DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R16_FLOAT
            | DXGI_FORMAT_R16G16_UNORM
            | DXGI_FORMAT_R16_UNORM
            | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
            | DXGI_FORMAT_R24_UNORM_X8_TYPELESS
            | DXGI_FORMAT_D32_FLOAT
            | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            | DXGI_FORMAT_D24_UNORM_S8_UINT
            | DXGI_FORMAT_D16_UNORM
            | DXGI_FORMAT_R16G16B16A16_SNORM
            | DXGI_FORMAT_R16G16_SNORM
            | DXGI_FORMAT_R16_SNORM
            | DXGI_FORMAT_R8G8B8A8_SNORM
            | DXGI_FORMAT_R8G8_SNORM
            | DXGI_FORMAT_R8_SNORM
            | DXGI_FORMAT_BC4_SNORM
            | DXGI_FORMAT_BC5_SNORM
    ) && !integer_format(format)
}

/// Whether DXGI `format` is read as integers.
fn integer_format(format: u32) -> bool {
    matches!(
        DXGI_FORMAT(format as i32),
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_X24_TYPELESS_G8_UINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures get the stand-in; numbers keep zeros.
    #[test]
    fn numbers_stay_zero() {
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_BC5_UNORM] {
            assert!(gray_fits(format.0 as u32), "{format:?}");
        }
        for format in [
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R16_FLOAT,
            DXGI_FORMAT_R16_UNORM,
            DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_SNORM,
            DXGI_FORMAT_BC5_SNORM,
            DXGI_FORMAT_R32_UINT,
            DXGI_FORMAT_R8G8B8A8_UINT,
            DXGI_FORMAT_R16G16_SINT,
            DXGI_FORMAT_UNKNOWN,
        ] {
            assert!(!gray_fits(format.0 as u32), "{format:?}");
        }
    }

    /// Off by default: a waiting slot is null, as before.
    #[test]
    fn off_unless_set() {
        if std::env::var_os("VICTORY_WAIT_STANDIN").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            let view = View::Shader(0, None);
            assert!(!waits_gray(&view));
        }
    }
}
