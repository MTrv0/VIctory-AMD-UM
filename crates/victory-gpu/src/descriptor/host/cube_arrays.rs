//! Whether the title makes cube array views at all (a diagnostics line).
//!
//! The translator takes a cube array as a cube (`victory_shader`'s image
//! lowering: "the view is taken as a cube, not a cube array"), so a shader
//! reading cube k > 0 of such a view reads cube 0 of it. No line in a run
//! says the title has none, and so nothing there to fix; lines name the
//! shapes it makes.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// Notes the view `desc` of `texture` if it is a cube array: each distinct
/// shape (first face, cubes, the texture's slices) said once, the first 32,
/// and a line at every power of two of the count since the start.
pub(super) fn note(texture: &ID3D12Resource, desc: Option<&D3D12_SHADER_RESOURCE_VIEW_DESC>) {
    let Some(d) = desc.filter(|d| d.ViewDimension == D3D12_SRV_DIMENSION_TEXTURECUBEARRAY) else {
        return;
    };
    static SEEN: Mutex<Vec<(u32, u32, u32)>> = Mutex::new(Vec::new());
    static MADE: AtomicU64 = AtomicU64::new(0);
    let n = MADE.fetch_add(1, Ordering::Relaxed) + 1;
    // SAFETY: the member its dimension says.
    let a = unsafe { d.Anonymous.TextureCubeArray };
    // SAFETY: a live resource.
    let slices = u32::from(unsafe { texture.GetDesc() }.DepthOrArraySize);
    let shape = (a.First2DArrayFace, a.NumCubes, slices);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let new = !seen.contains(&shape);
    if new && seen.len() < 32 {
        seen.push(shape);
    } else if !n.is_power_of_two() {
        return;
    }
    tracing::info!(
        made = n,
        first_face = a.First2DArrayFace,
        cubes = a.NumCubes,
        slices,
        levels = a.MipLevels,
        "a cube array view (shaders read cube 0 of it: the translator takes cube arrays as cubes)"
    );
}
