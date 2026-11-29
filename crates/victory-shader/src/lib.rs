//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

/// The version of what the translator makes, part of the key of every
/// cached translation (`victory-gpu`'s `shader_cache`): **bump it with any
/// change that changes the translation of a shader** (its DXIL or what the
/// host binds for it). Changes that do not (speed, diagnostics, tests,
/// shaders that did not translate before) leave it, and every shader
/// translated before is kept across the rebuild. `victory shaders`
/// translates again what an earlier build of the translator cached and says
/// how many came out different: if any did, the bump was due.
///
/// 4: `v_div_fixup_f32` lets a zero numerator or an infinite denominator
/// win over a NaN quotient, and a `v_cndmask_b32` on a mask held as a
/// number asks for the console's lanes (VIctory-NVIDIA feb90ad, e399f15).
///
/// 5: `s_min`/`s_max` set SCC to their comparison; byte and halfword loads
/// through a constant buffer view read their own bytes; whole-wave sections
/// keep which lane a value from before them came from; SDWA WORD_0 with
/// UNUSED_SEXT sign-extends; instance and procedural node tests answer all
/// ones; f16 inline constants in whole-wave sections; the POPS collision
/// id seeds wave id 1 (VIctory-NVIDIA 532127a, b8a10fc, 6bb83a7, c8c8913,
/// a265798, 4368743). `VICTORY_QUAD_GUARD=1` has a cache key of its own.
///
/// 6: preserve killed lanes as helpers in live quads, with a retry for
/// shaders that need the previous constant-mask behavior (7900XTX PR #354).
///
/// 7: 16-bit typed buffer accesses through a descriptor at a fixed place in
/// a table move their bits as unsigned integers and name the place
/// (`HostShader::half_views`, also in the cache's record); so does a format
/// load read only as halves. `VICTORY_HALF_VIEWS=0` has a cache key of its
/// own.
///
/// 8: `v_writelane_b32` writes its lane outside EXEC too and masks the lane
/// select to the wave; `s_lshl1..4_add_u32` set SCC to the carry out of the
/// 64-bit sum; `v_cvt_i32/u32/flr_i32/rpi_i32_f32` saturate in the DXIL
/// itself (NaN to 0, a number past the range to its top) instead of leaning
/// on the driver's conversion; with `VICTORY_F16_NEAREST=1` the f16 results of
/// `v_pk_*` float operations and `v_fma_mixlo/hi_f16` round as the 16-bit VOP
/// operations do. `VICTORY_F32_DENORM` and `VICTORY_CS_DERIVATIVES` are in
/// the cache key only while set; the programs `VICTORY_ZERO_MIP_LOADS` names
/// are never cached.
pub const TRANSLATOR_VERSION: u32 = 8;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}
