//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::emit::Written;
use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    /// By entry: whether the shader's code can write through it
    /// ([`victory_shader::emit::Written`]; [`readable`] goes by it while
    /// [`written_views`] is on).
    written: Vec<bool>,
    indexed: Vec<RootIndexedView>,
    /// Whether it can write through a view of the table it picks at an
    /// index it computes (`indexed`, and any not among the entries).
    indexed_written: bool,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
    /// Descriptor numbers the shader moves halves through
    /// ([`TablePlan::with_halves`]), in order.
    halves: Vec<u32>,
}

impl TablePlan {
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView], written: &Written) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                written: Vec::new(),
                by_descriptor: Vec::new(),
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
                indexed_written: written.table(slot),
                halves: Vec::new(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| u.root == RootType::Table) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            // (The shader's heap index is the table's offset in the heap plus
            // the entry's place, over 32; the place's descriptor is that one
            // where the table begins on a descriptor, which `tables` checks.)
            group.written.push(written.table_view(u.slot, u.table_offset_dwords / 8));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
        }
        Self { groups, direct }
    }

    /// The plan with the table descriptors its shader moves sixteen bits a
    /// channel through as unsigned integers
    /// (`victory_shader::emit::HostShader::half_views`, root parameter and
    /// dword): a table with a 16-bit float or signed buffer view at one of
    /// them is made afresh for the draw, with that view in the unsigned
    /// format of the same layout (`descriptor::host::half_view`), and the
    /// table reaches them also past the range starts its entries give. The
    /// title's own slot keeps the title's format for the shaders that read
    /// it as floats. (A place off a descriptor's start names none.)
    pub(crate) fn with_halves(mut self, half: &[(u8, u32)]) -> Self {
        for &(slot, at) in half.iter().filter(|h| h.1 % 8 == 0) {
            if let Some(group) = self.groups.iter_mut().find(|g| g.slot == slot) {
                group.halves.push(at / 8);
            }
        }
        for group in &mut self.groups {
            group.halves.sort_unstable();
            group.halves.dedup();
        }
        self
    }

    /// What a table of root parameter `slot` made afresh holds at
    /// `descriptor` in place of `view`, the title's ([`TableGroup::half_shown`]).
    #[cfg(test)]
    pub(crate) fn half_shown(&self, slot: u8, descriptor: u32, view: &View) -> Option<View> {
        self.groups.iter().find(|g| g.slot == slot)?.half_shown(descriptor, view)
    }
}

impl TableGroup {
    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    /// What a table made afresh holds at `descriptor` in place of `view`, the
    /// title's: its unsigned twin where the shader moves halves through it
    /// ([`TablePlan::with_halves`]), else `None` (the title's view).
    fn half_shown(&self, descriptor: u32, view: &View) -> Option<View> {
        self.halves.binary_search(&descriptor).ok()?;
        crate::descriptor::host::half_view(view)
    }

    /// Whether the shader can write through the view at `descriptor`: the
    /// entry's, or, not an entry, as a view picked by index.
    fn written_at(&self, descriptor: u32) -> bool {
        match self.by_descriptor.binary_search_by_key(&descriptor, |item| item.0) {
            Ok(i) => self.written[self.by_descriptor[i].1],
            Err(_) => self.indexed_written,
        }
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// While a draw's tables are walked (`State::bind`): whether one of
    /// them showed a slot null because its view is a placed shader view of
    /// a texture at address 0 (`crate::descriptor::host::zero_placed`).
    static ZERO_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames between looks at an uploaded texture picked by index after the
/// last of [`RECHECK_FRAMES`] (`VICTORY_RECHECK_LATE=<frames>`; unset: none,
/// as before: a texture whose memory the title fills later than about 576
/// frames after its upload, with nothing to tell of it, kept what it held).
/// An experiment for faces that show specks from afar (2026-11-27): a find
/// by such a look says `looks=4` or more in the "changed after its upload"
/// warning.
fn recheck_late() -> Option<u64> {
    static FRAMES: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| {
        let frames = std::env::var("VICTORY_RECHECK_LATE").ok()?.trim().parse::<u64>().ok().filter(|n| *n > 0)?;
        tracing::info!(frames, "VICTORY_RECHECK_LATE: uploaded textures picked by index are looked at again for as long as they are shown");
        Some(frames)
    })
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
const BAKE_PIXEL_SHADERS: [&str; 4] =
    ["c0a7fe77b1862e10", "0d1575a396dfe513", "b7cfd8dda91ebb6b", "280967ad158cee0b"];

/// The pixel shaders of the bake whose sources are brought up to date
/// before each draw ([`State::bring_bake_sources`]): those above, and the
/// other `PS_DecorationBlend_*` the title binds (our logs: 0000, 0001,
/// 0011, 1011; the other tree's list has the first three). Not for the
/// pass ahead of a bake: its budget stays with the four above, as before.
const BAKE_SOURCE_SHADERS: [&str; 8] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "d126bcae5d5d8d26",
    "fa455c8a3c32577b",
    "fcee612943c008e0",
    "22d21ee7c2852275",
];

/// Whether the bake's programs are also known by the name the title's build
/// left in them (`VICTORY_BAKE_BY_NAME=1`; off by default, as it gives
/// draws of programs not in the lists above a pass of their own). Our runs
/// translate `PS_BakeDecorations_1010` (2cdb8b7466ba0b3f), of the same
/// family and build as `PS_BakeDecorations_0000` (c0a7fe77b1862e10, in
/// both lists), and its draws got neither the pass ahead nor their sources
/// brought up to date (one run of ours bound it).
fn bake_by_name() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_BY_NAME").is_some_and(|v| v == "1"))
}

/// What a program's name says of it as a bake's ([`bake_by_name`]): whether
/// it gets the pass ahead of a bake ([`BAKE_PIXEL_SHADERS`]: as there, the
/// `PS_BakeDecorations_*` family), and whether its sources are brought up to
/// date ([`BAKE_SOURCE_SHADERS`]: those and the `PS_DecorationBlend_*`).
/// The blends stay out of the pass by name, as they are out of it by hash
/// (but two of them listed): its budget is kept for the bake programs.
fn bake_family(name: Option<&str>) -> (bool, bool) {
    match name {
        Some(n) if n.contains("PS_BakeDecorations_") => (true, true),
        Some(n) if n.contains("PS_DecorationBlend_") => (false, true),
        _ => (false, false),
    }
}

/// [`bake_family`] of a shader of a draw, by its hash in `list` or (with
/// [`bake_by_name`]) by its name: `sources` picks the second list.
fn bake_program(shader: &crate::pipeline::Shader, sources: bool) -> bool {
    let list: &[&str] = if sources { &BAKE_SOURCE_SHADERS } else { &BAKE_PIXEL_SHADERS };
    list.contains(&shader.hash.as_str()) || {
        let (pass, source) = if bake_by_name() { bake_family(shader.name_kept()) } else { (false, false) };
        if sources { source } else { pass }
    }
}

/// A bake draw that gets no pass ahead of it: the frame's bakes have used
/// their time ([`early_budgets`]). What it samples and is not on the card
/// is baked wrong for the run, so the log says so (the first 16, then at
/// powers of two).
fn note_bake_without_pass(frame: u64) {
    static SPENT_OUT: AtomicU64 = AtomicU64::new(0);
    let n = SPENT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
        tracing::warn!(
            frame,
            queued_at_the_last_pass = slots,
            due_at_the_last_pass = due,
            draws_so_far = n,
            "a bake draw gets no texture pass: the frame's bakes have used their time (VICTORY_BAKE_TEXTURES_MS)"
        );
    }
}

/// The pass ahead of a bake draw ([`State::heap_textures`] with a bake's
/// budget) that did not bring every due slot up to date: `due` slots,
/// `left` (not reached, and what ended the pass: bytes, time, room, commit
/// or staging), `refused` for want of the card's room, `uploaded` by it.
/// The bake may sample what is not on the card (blocks of noise on a
/// character's clothes or skin, in some launches). The first 16, then at
/// powers of two.
fn note_bake_pass_left(
    frame: u64,
    due: usize,
    left: (usize, &str),
    refused: u64,
    uploaded: u64,
    took: std::time::Duration,
) {
    static LEFT: AtomicU64 = AtomicU64::new(0);
    let n = LEFT.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::warn!(
            frame,
            due,
            not_reached = left.0,
            ended_by = left.1,
            refused_for_room = refused,
            uploaded,
            ms = took.as_millis() as u64,
            passes_so_far = n,
            "the pass ahead of a bake draw left due textures as they were: the bake may sample what is not on the card"
        );
    }
}

/// The counts [`State::bring_bake_sources`] keeps, since the start: bake
/// draws; sources found; of them, already what title memory holds; slots
/// that showed another view; textures without a host copy yet; host
/// written textures published; sources whose memory is not mapped; host
/// copies that held other bytes; uploads that could not be made; and
/// slots made but held back for lists sent before them
/// (`crate::descriptor::host::show_new_later`: the bake reads what the
/// slot showed before, or the neutral texture).
const BAKE_SOURCE_COUNTS: usize = 10;
static BAKE_SOURCES: [AtomicU64; BAKE_SOURCE_COUNTS] = [const { AtomicU64::new(0) }; BAKE_SOURCE_COUNTS];

/// The records of its decorations a bake reads ([`State::bake_sources`]),
/// from the words of a constant buffer of its: the first and the end record
/// at byte 0x78, if they make a range of at most 256 records.
fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

/// The slot numbers among `words` (each once, in the order they come: the
/// constants' first, at most 1,024): those not 0 that `names_texture` says
/// hold a texture view.
fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

/// Adds one bake's counts to [`BAKE_SOURCES`] and says them: every bake
/// that found a source not up to date (the first 256), and the totals at
/// bakes 1, 2, 4, 8 ...
fn note_bake_sources(frame: u64, n: [u64; BAKE_SOURCE_COUNTS]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let all: Vec<u64> = BAKE_SOURCES
        .iter()
        .zip(n)
        .map(|(total, one)| total.fetch_add(one, Ordering::Relaxed) + one)
        .collect();
    let stale = n[3] + n[4] + n[7] + n[5];
    if stale > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(
            frame,
            sources = n[1],
            current = n[2],
            showed_another_view = n[3],
            no_host_copy = n[4],
            other_bytes = n[7],
            host_written_published = n[5],
            not_mapped = n[6],
            failed = n[8],
            shown_later = n[9],
            "a decoration bake's sources were not what title memory holds: brought up to date before the bake (VICTORY_BAKE_SOURCES=0: not)"
        );
    }
    if all[0].is_power_of_two() {
        tracing::info!(
            bakes = all[0],
            sources = all[1],
            current = all[2],
            showed_another_view = all[3],
            no_host_copy = all[4],
            other_bytes = all[7],
            host_written_published = all[5],
            not_mapped = all[6],
            failed = all[8],
            shown_later = all[9],
            "decoration bakes' sources, since the start"
        );
    }
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// Whether, of a shader that can store to buffers, only the unordered access
/// views its code can write through ([`victory_shader::emit::Written`]) are
/// given to shaders as written, root views and table views alike. Before,
/// a program that stores into one of its five views had all five
/// snapshotted and compared, and a root view to the end of its buffer: per
/// frame 97-135 MB compared on the submitting thread (snapshots 7.1-7.7 ms),
/// 60 MB of it in the eight largest ranges, under 0.04 MB of those written
/// back. A view picked by an index the program computes (from the heap, or
/// a table's at a computed place) and title memory by address keep the old
/// rule. OFF unless asked for (`VICTORY_WRITTEN_VIEWS=1`, or named in
/// `VICTORY_AB`) until it has run beside the old rule with the game: a
/// write it missed would show as what the title's culling writes not coming
/// back, which is what is being looked for (2026-11-27). `=0` declares every such view
/// of a program that stores, as before (in diagnostics builds flippable
/// within a run with `VICTORY_AB`). It changes nothing in the translation:
/// the record is made with every translation, so the shader cache's key
/// does not follow the switch.
fn written_views() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var_os("VICTORY_WRITTEN_VIEWS").is_some()
            || std::env::var("VICTORY_AB").is_ok_and(|v| v.contains("VICTORY_WRITTEN_VIEWS"))
    }) && crate::toggled!("VICTORY_WRITTEN_VIEWS")
}

/// What a draw does with what its shader may store through a root view.
#[derive(Clone, Copy, PartialEq)]
enum RootWrites {
    /// Nothing: the shader cannot store to buffers (or is quarantined).
    No,
    /// Given to shaders as written: looked for and copied back afterwards.
    Yes,
    /// Not, by [`written_views`]: the shader stores, but not through it.
    NotThisView,
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions whose arguments or count lie in title memory
/// the card reads in place (renderer port 1, `VICTORY_PORT_CONSTANTS=1`) are
/// clamped alone, right before they run (`VICTORY_PORT_CONSTANTS_ORDER`; `=0`:
/// in batches and windows as any other).
///
/// A batch or a window clamps records ahead: in the pass recorded where it
/// was opened, before the commands between it and the execution that reads
/// the record. For a host copy that is fine, its bytes are the title's of
/// the submission. Where the card reads the title's memory in place, the
/// records the title's culling passes write between the two are read before
/// they are written: the execution draws the records of an earlier frame,
/// or none. With port 1 on, palms and trees in the boat mission's cutscene
/// were missing for runs of frames while the camera moved (runs pop-5,
/// pop-11 to pop-13), and with ports 1 and 5 off they were not (pop-10;
/// POPIN.md).
fn in_place_order() -> bool {
    crate::toggled!("VICTORY_PORT_CONSTANTS_ORDER")
}

/// With [`in_place_order`]: such executions never in a batch (unset or
/// `VICTORY_PORT_CONSTANTS_ORDER_ALONE=1`: the palms stayed in every frame,
/// run pop-14). `=0`: in a batch opened after the last shader that may
/// write buffers; not enough, the palms still came and went (run pop-15).
fn in_place_alone() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PORT_CONSTANTS_ORDER_ALONE").is_none_or(|v| v != "0"))
}

/// Since the last line: indirect executions with arguments in place, those
/// clamped alone for it, and the 1 MiB ranges they came from (diagnostics).
static IN_PLACE_INDIRECT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_PLACE_RANGES: std::sync::Mutex<std::collections::BTreeMap<u64, [u64; 3]>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// An indirect execution of `kind` with its arguments at `arguments` in place.
fn in_place_indirect(arguments: u64, kind: u32) {
    IN_PLACE_INDIRECT[0].fetch_add(1, Ordering::Relaxed);
    IN_PLACE_INDIRECT[1].fetch_add(u64::from(in_place_order()), Ordering::Relaxed);
    let slot = match kind {
        2 => 1,
        10 => 2,
        _ => 0,
    };
    let mut ranges = IN_PLACE_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges.entry(arguments >> 20).or_default()[slot] += 1;
}

/// With the frame line: indirect executions with arguments in place per
/// frame over `frames`, and the ranges most of them came from.
pub(crate) fn in_place_indirect_line(frames: f64) {
    let [all, alone] = [0, 1].map(|i| IN_PLACE_INDIRECT[i].swap(0, Ordering::Relaxed));
    if all == 0 {
        return;
    }
    let ranges = std::mem::take(&mut *IN_PLACE_RANGES.lock().unwrap_or_else(|e| e.into_inner()));
    let mut by: Vec<(u64, [u64; 3])> = ranges.into_iter().collect();
    by.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
    let top: Vec<String> = by
        .iter()
        .take(6)
        .map(|(mb, n)| format!("{:#x}+1MiB: {:.0} draws {:.0} dispatches {:.0} mesh", mb << 20, n[0] as f64 / frames, n[1] as f64 / frames, n[2] as f64 / frames))
        .collect();
    tracing::info!(
        "renderer port 1: indirect executions with arguments or count in place per frame: {:.0}, of them {:.0} clamped after every shader write before them (VICTORY_PORT_CONSTANTS_ORDER); from {} ranges of 1 MiB, the busiest: {}",
        all as f64 / frames,
        alone as f64 / frames,
        by.len(),
        top.join("; ")
    );
}

/// Diagnostics: indirect executions since the last line, by how their
/// records were clamped: from an open batch, opening a batch, from a window
/// clamped ahead, a window clamped, clamped alone.
#[cfg(feature = "diagnostics")]
static INDIRECT_PATHS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Diagnostics: open clamp batches ended since the last line, by why (the
/// `END_*` numbers). Some 200 clamp passes a frame stay with the batches on,
/// and nothing said which of these ends opens each next one.
#[cfg(feature = "diagnostics")]
static BATCH_ENDS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// Why a batch ends: a copy into a buffer; the title's wait after dispatches
/// wrote (`VICTORY_INDIRECT_BATCH=2`); a draw after dispatches that wrote;
/// another host list or this one after its reset; a record of a source the
/// batch cannot read; the table full (or the record not placeable); arguments
/// in place after a write (renderer port 1); shaders that write buffers
/// (`VICTORY_INDIRECT_BATCH=1`); a draw whose shaders store to buffers.
const END_COPY: usize = 0;
const END_SYNCED: usize = 1;
const END_DRAW_AFTER_DISPATCHES: usize = 2;
const END_LIST: usize = 3;
const END_SOURCE: usize = 4;
const END_FULL: usize = 5;
const END_IN_PLACE: usize = 6;
const END_WRITTEN: usize = 7;
const END_STORING_DRAW: usize = 8;

/// Counts an indirect execution by its path ([`INDIRECT_PATHS`]).
#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn indirect_path(path: usize) {
    #[cfg(feature = "diagnostics")]
    INDIRECT_PATHS[path].fetch_add(1, Ordering::Relaxed);
}

/// With the copy statistics' line of waits: [`BATCH_ENDS`] and
/// [`INDIRECT_PATHS`] per frame over `frames`.
#[cfg(feature = "diagnostics")]
pub(crate) fn indirect_batch_line(frames: f64) {
    let e = BATCH_ENDS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let n = INDIRECT_PATHS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if e.iter().chain(&n).all(|&v| v == 0.0) {
        return;
    }
    tracing::info!(
        "  clamp batches ended per frame, by why (VICTORY_INDIRECT_BATCH={}): {:.1} a copy into a buffer, {:.1} the title's wait \
         after writes, {:.1} a draw after dispatches, {:.1} another host list, {:.1} a source the batch cannot read (it reads {}), \
         {:.1} its table full, {:.1} arguments in place after a write, {:.1} shaders that write buffers, {:.1} a draw that stores; \
         indirect executions per frame by clamp: {:.1} from an open batch, {:.1} opening a batch, {:.1} from a window, {:.1} a \
         window clamped, {:.1} clamped alone",
        batches(),
        e[END_COPY],
        e[END_SYNCED],
        e[END_DRAW_AFTER_DISPATCHES],
        e[END_LIST],
        e[END_SOURCE],
        crate::indirect::batch::SOURCES,
        e[END_FULL],
        e[END_IN_PLACE],
        e[END_WRITTEN],
        e[END_STORING_DRAW],
        n[0],
        n[1],
        n[2],
        n[3],
        n[4]
    );
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// What a list keeps of a shader-resource record its draws handled
/// (`VICTORY_DRAW_CACHES`, [`State::table_entry`]): by what stays the same
/// while the record needs nothing done again.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct SrvKey {
    /// The record's words (never all zero for a view: its tag).
    words: [u32; 3],
    /// The depth target the draw only tests ([`TESTED_DEPTH`]): a view of
    /// it is brought to another state.
    tested: usize,
    /// The list's [`HostList::write_epoch`]: no two lists have the same,
    /// and it moves when something the view's readiness goes by changes.
    epoch: u64,
    /// [`crate::descriptor::retired`]: the words name the same live view.
    retired: u64,
}

/// What [`readable`] did for a record, to be done over without it: it
/// read the tested depth target; the view is a placed one at address 0
/// ([`ZERO_READ`]).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct SrvDid {
    depth: bool,
    zero: bool,
}

impl SrvDid {
    /// What [`readable`] leaves for the draw that asked, set as it would be.
    fn again(self) {
        if self.depth {
            let (tested, _) = TESTED_DEPTH.get();
            TESTED_DEPTH.set((tested, true));
        }
        if self.zero {
            ZERO_READ.set(true);
        }
    }
}

/// The records a list's draws read through tables and brought up to date
/// (`VICTORY_DRAW_CACHES`): two tables of 256 places, each place the last
/// record that fell there. `direct`: the records at their title slot (the
/// slot's descriptor made and marked a table's in that frame); `ready`:
/// the records wherever they lie (what they show brought up to date).
struct SrvCaches {
    direct: [(u64, u64, SrvKey, SrvDid); 256],
    ready: [(SrvKey, SrvDid); 256],
}

impl SrvCaches {
    fn new() -> Box<Self> {
        Box::new(Self { direct: [(0, 0, SrvKey::default(), SrvDid::default()); 256], ready: [(SrvKey::default(), SrvDid::default()); 256] })
    }

    fn direct_place(handle: u64, words: [u32; 3]) -> usize {
        (((handle >> 5) ^ u64::from(words[1]) ^ (u64::from(words[2]) << 1)) & 255) as usize
    }

    fn ready_place(words: [u32; 3]) -> usize {
        ((words[1] ^ words[2].rotate_left(7)) & 255) as usize
    }

    /// What was done for the record at title slot `handle` in `frame`, if
    /// nothing it goes by has changed.
    fn direct(&self, handle: u64, frame: u64, key: SrvKey) -> Option<SrvDid> {
        let (h, f, k, did) = self.direct[Self::direct_place(handle, key.words)];
        (h == handle && f == frame && k == key).then_some(did)
    }

    fn note_direct(&mut self, handle: u64, frame: u64, key: SrvKey, did: SrvDid) {
        self.direct[Self::direct_place(handle, key.words)] = (handle, frame, key, did);
    }

    /// What bringing the record's view up to date did, if nothing it goes
    /// by has changed.
    fn ready(&self, key: SrvKey) -> Option<SrvDid> {
        let (k, did) = self.ready[Self::ready_place(key.words)];
        (k == key).then_some(did)
    }

    fn note_ready(&mut self, key: SrvKey, did: SrvDid) {
        self.ready[Self::ready_place(key.words)] = (key, did);
    }
}

/// Since the last frame-rate line, with `VICTORY_DRAW_CACHES`: table
/// entries a draw left alone as handled at their slot, entries whose view
/// was known brought up to date, and entries handled in full.
static SRV_CACHED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the frame-rate line: what the lists' records of handled table
/// entries saved.
#[cfg(feature = "diagnostics")]
pub(crate) fn draw_caches_log(frames: f64) {
    let [direct, ready, full] = [0, 1, 2].map(|i| SRV_CACHED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if direct + ready + full > 0.0 {
        tracing::info!(
            "shader-resource table entries per frame with the lists' records of them (VICTORY_DRAW_CACHES=1): {direct:.0} left alone as handled \
             at their slot by an earlier draw of the list, {ready:.0} more whose view was brought up to date by one, {full:.0} handled in full"
        );
    }
}

/// `VICTORY_TABLE_CENSUS=1` (off unless set; changes nothing): a count of
/// the tables made afresh for draws ([`State::tables`]), by whether the
/// list had the same table already, or one that differs from it only in
/// its constant buffers, or neither.
///
/// Why: a table with a constant buffer is made afresh for every draw whose
/// constants differ, entry by entry (a profile of 2026-12-01 has 70 % of
/// the translating threads' time under `tables`), though its textures and
/// buffers may be those of the list's draw before. How often they are is
/// what a table made from an earlier one's views in one copy would go by,
/// and is not known.
fn table_census() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| table_census_asked(std::env::var("VICTORY_TABLE_CENSUS").ok().as_deref()))
}

fn table_census_asked(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Since the last line: tables asked for afresh; found made in the list
/// already; new with the views of an earlier one of the list but for its
/// constant buffers, and no view written or picked by index; the same with
/// such views; new altogether; the slots of the new ones; their constant
/// buffers.
static TABLE_CENSUS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// What a table counts as: 1 the list has it, 2 new but for its constant
/// buffers and plain, 3 the same and not plain, 4 new.
fn table_kind(found: bool, shape_seen: bool, plain: bool) -> usize {
    match (found, shape_seen, plain) {
        (true, ..) => 1,
        (false, true, true) => 2,
        (false, true, false) => 3,
        (false, false, _) => 4,
    }
}

/// For the frame-rate line: the tables' census.
#[cfg(feature = "diagnostics")]
pub(crate) fn table_census_log(frames: f64) {
    if !table_census() {
        return;
    }
    let c: Vec<f64> = TABLE_CENSUS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let new = c[2] + c[3] + c[4];
    tracing::info!(
        "tables made afresh for draws, a census per frame (VICTORY_TABLE_CENSUS=1; nothing is changed by it): {:.0} asked for; {:.0} the list had made already; \
         {:.0} new but for their constant buffers (the views of an earlier table of the list), with no view written or picked by index; {:.0} more so with \
         such views; {:.0} new altogether; the new ones have {:.1} slots and {:.1} constant buffers each",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        if new > 0.0 { c[5] / new } else { 0.0 },
        if new > 0.0 { c[6] / new } else { 0.0 },
    );
}

#[cfg(test)]
mod table_census_tests {
    /// Only `1` asks for the census; a table the list has is that whatever
    /// else; a new one is told by its views and by whether it is plain.
    #[test]
    fn a_table_is_counted_by_what_the_list_had_of_it() {
        use super::{table_census_asked, table_kind};
        assert!(table_census_asked(Some("1")) && !table_census_asked(None) && !table_census_asked(Some("0")));
        assert_eq!(table_kind(true, true, false), 1);
        assert_eq!(table_kind(true, false, true), 1);
        assert_eq!(table_kind(false, true, true), 2);
        assert_eq!(table_kind(false, true, false), 3);
        assert_eq!(table_kind(false, false, true), 4);
    }
}

#[cfg(test)]
mod srv_caches_tests {
    use super::{SrvCaches, SrvDid, SrvKey};

    fn key(words: [u32; 3], tested: usize, epoch: u64, retired: u64) -> SrvKey {
        SrvKey { words, tested, epoch, retired }
    }

    /// A record handled is found again only while everything it goes by is
    /// the same: its words, the tested depth target, the list's epoch, the
    /// count of views gone stale; at its slot, also the slot and the frame.
    #[test]
    fn a_record_is_found_again_only_while_nothing_it_goes_by_changed() {
        let mut c = SrvCaches::new();
        let words = [7, 41, 3];
        let k = key(words, 0x1000, 9, 2);
        let did = SrvDid { depth: true, zero: false };
        assert_eq!(c.ready(k), None);
        assert_eq!(c.direct(0x4000, 5, k), None);
        c.note_ready(k, did);
        c.note_direct(0x4000, 5, k, did);
        assert_eq!(c.ready(k), Some(did));
        assert_eq!(c.direct(0x4000, 5, k), Some(did));
        for other in [key([7, 41, 4], 0x1000, 9, 2), key(words, 0, 9, 2), key(words, 0x1000, 10, 2), key(words, 0x1000, 9, 3)] {
            assert_eq!(c.ready(other), None, "{other:?}");
            assert_eq!(c.direct(0x4000, 5, other), None, "{other:?}");
        }
        // Another slot holding the same record, and the next frame.
        assert_eq!(c.direct(0x4020, 5, k), None);
        assert_eq!(c.direct(0x4000, 6, k), None);
    }

    /// Nothing is found in tables never written: a record's tag is never 0,
    /// and an empty place holds words of zeros.
    #[test]
    fn an_empty_place_matches_no_record() {
        let c = SrvCaches::new();
        assert_eq!(c.ready(SrvKey::default()), Some(SrvDid::default()), "the empty key is not a record's");
        assert_eq!(c.ready(key([crate::descriptor::VIEW_TAG, 0, 1], 0, 0, 0)), None);
        assert_eq!(c.direct(0, 0, key([crate::descriptor::VIEW_TAG, 0, 1], 0, 0, 0)), None);
    }

    /// A record that falls on another's place takes it: the older one is
    /// handled in full again, never taken for the newer.
    #[test]
    fn the_last_record_at_a_place_holds_it() {
        let mut c = SrvCaches::new();
        let (a, b) = (key([7, 1, 1], 0, 4, 0), key([7, 257, 1], 0, 4, 0));
        assert_eq!(SrvCaches::ready_place(a.words), SrvCaches::ready_place(b.words));
        c.note_ready(a, SrvDid { depth: false, zero: true });
        c.note_ready(b, SrvDid::default());
        assert_eq!(c.ready(a), None);
        assert_eq!(c.ready(b), Some(SrvDid::default()));
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    /// The shader-resource records this list's draws handled
    /// (`VICTORY_DRAW_CACHES`; none until the first).
    srv_caches: Option<Box<SrvCaches>>,
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The title's last OMSetSampleMaskX on this list, if any (with
    /// `VICTORY_SAMPLE_MASK=1` forgotten at the next pipeline, as the
    /// console does: `crate::pipeline::quad`).
    sample_mask: Option<u64>,
    /// The pixels of each quad the draw being bound keeps, for its pixel
    /// shader in the quad sample mask's form
    /// (`victory_shader::emit::USER_QUAD_MASK`).
    quad_pixels: u32,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    user: Vec<u32>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The dynamic slots the list holds: title heap, host heap id, first,
    /// count; given back when the list has run, is reset or released.
    dynamic: Vec<(usize, u64, u32, u32)>,
    /// The census of tables made afresh (`VICTORY_TABLE_CENSUS`): the new
    /// ones' slots and views other than constant buffers, by a hash.
    table_shapes: std::collections::HashSet<(u32, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// How many runs of dynamic slots this recording took in all (for the
    /// next one's room, `VICTORY_KEEP_ROOM`).
    dynamic_runs: usize,
    /// With `VICTORY_DYNAMIC_SLAB`: the run of dynamic slots tables of this
    /// list are cut from (title heap, host heap id, the next slot, slots
    /// left). The run is in `dynamic` whole; this is only where the next
    /// table starts.
    dynamic_slab: Option<(usize, u64, u32, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// [`State::bind`] binds again from the start, after a pass of ours
    /// recorded in the middle of it took the title's state
    /// (`VICTORY_PLANE_NOW`, [`HostList::take_title_state_lost`]).
    rebinding: bool,
    /// Which of the parts the list is cut into at its waits records now
    /// (one more at each cut, `crate::list::cut`; [`made_before_a_cut`]).
    part: u32,
    /// What its fresh tables show, held by the list, and the runs of its
    /// tables made so, nulled before they are given back
    /// (`crate::descriptor::host::Held`, `VICTORY_LIST_HOLDS`).
    held: crate::descriptor::host::Held,
    nulled: crate::descriptor::host::Runs,
}

impl Drop for State {
    fn drop(&mut self) {
        let slots = self.dynamic_runs;
        self.let_go_tables();
        if crate::host::keep_room() {
            self.give_room(slots);
        }
    }
}

/// What a recording's state leaves for the next one begun
/// (`VICTORY_KEEP_ROOM`, `crate::host::keep_room`): its tables' memory,
/// empty, and how many runs of dynamic slots it took. A title list's state
/// goes with its submission (`crate::list::detach_parts`) and the list
/// begins the next recording with a new one, so the room goes round by
/// [`STATE_ROOMS`], not with the list.
#[derive(Default)]
struct StateRoom {
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// (Its entries are another list's: none can be found again, a list's
    /// epoch being no other's.)
    srv_caches: Option<Box<SrvCaches>>,
    slots: usize,
}

// SAFETY: its tables are empty and the records are plain numbers: only
// memory moves.
unsafe impl Send for StateRoom {}

static STATE_ROOMS: std::sync::Mutex<Vec<StateRoom>> = std::sync::Mutex::new(Vec::new());

/// The most rooms kept, and the most entries a kept table has room for.
const STATE_ROOMS_KEPT: usize = 128;
const STATE_ROOM_MOST: usize = 4096;

impl State {
    /// The state goes: its tables' memory is left for the next recording.
    /// `slots`: the runs of dynamic slots it held.
    fn give_room(&mut self, slots: usize) {
        let mut room = StateRoom {
            fresh_tables: std::mem::take(&mut self.fresh_tables),
            root_srv_slots: std::mem::take(&mut self.root_srv_slots),
            root_uav_slots: std::mem::take(&mut self.root_uav_slots),
            srv_caches: self.srv_caches.take(),
            slots: slots.min(STATE_ROOM_MOST),
        };
        room.fresh_tables.clear();
        room.root_srv_slots.clear();
        room.root_uav_slots.clear();
        room.fresh_tables.shrink_to(STATE_ROOM_MOST);
        room.root_srv_slots.shrink_to(STATE_ROOM_MOST);
        room.root_uav_slots.shrink_to(STATE_ROOM_MOST);
        if room.fresh_tables.capacity() == 0 && room.root_srv_slots.capacity() == 0 && room.root_uav_slots.capacity() == 0 && room.srv_caches.is_none() {
            return;
        }
        let mut rooms = STATE_ROOMS.lock().unwrap_or_else(|e| e.into_inner());
        if rooms.len() < STATE_ROOMS_KEPT {
            rooms.push(room);
        }
    }

    /// A recording begins with this state, new: a room left by another is
    /// its own from here on.
    fn take_room(&mut self) {
        let Some(room) = STATE_ROOMS.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
            return;
        };
        self.fresh_tables = room.fresh_tables;
        self.root_srv_slots = room.root_srv_slots;
        self.root_uav_slots = room.root_uav_slots;
        self.srv_caches = room.srv_caches;
        self.dynamic.reserve(room.slots);
    }
}

impl State {
    /// Gives back the dynamic slots the list holds, with what its tables
    /// held (`crate::descriptor::host::let_go`).
    fn let_go_tables(&mut self) {
        // Its views are done with too (`VICTORY_LIST_VIEWS_OWNED`).
        crate::descriptor::host::list_views_done(self.recording);
        crate::descriptor::host::let_go(
            std::mem::take(&mut self.nulled),
            std::mem::take(&mut self.dynamic),
            std::mem::take(&mut self.held),
        );
    }
}

/// `VICTORY_DYNAMIC_SLAB=<slots>` (off unless set; at most 1024; from
/// MTrv0/VIctory-AMD-UM#1, where it is 128): a list takes its dynamic slots
/// in runs of that many and cuts its tables from them, in place of one
/// search of the heap's map under its lock for each table. What a run has
/// left when a table does not fit, or when the list ends, is taken and not
/// used until the list has run: with many lists recorded at once the heap
/// can run out where it did not ("no free dynamic descriptor slots"), so it
/// is to be measured before it is a default.
fn dynamic_slab() -> u32 {
    static SLOTS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *SLOTS.get_or_init(|| {
        std::env::var("VICTORY_DYNAMIC_SLAB").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(0, |n| n.min(1024))
    })
}

impl State {
    /// `n` consecutive dynamic slots of `host` (the host heap of the title
    /// heap at `heap`) for this list, held until it has run: the first's
    /// index. Cut from the list's run with [`dynamic_slab`].
    fn take_dynamic(&mut self, heap: usize, host: &crate::descriptor::host::HostHeap, n: u32) -> Option<u32> {
        self.take_dynamic_in(dynamic_slab(), heap, host, n)
    }

    /// [`State::take_dynamic`] with runs of `slab` slots (0: none).
    fn take_dynamic_in(&mut self, slab: u32, heap: usize, host: &crate::descriptor::host::HostHeap, n: u32) -> Option<u32> {
        if slab != 0 {
            let id = host.id();
            if let Some((of, host_id, next, left)) = &mut self.dynamic_slab
                && (*of, *host_id) == (heap, id)
                && *left >= n
            {
                let first = *next;
                *next += n;
                *left -= n;
                return Some(first);
            }
            if n <= slab
                && let Some(base) = host.dynamic(slab)
            {
                self.dynamic.push((heap, id, base, slab));
                self.dynamic_runs += 1;
                self.dynamic_slab = Some((heap, id, base + n, slab - n));
                return Some(base);
            }
        }
        let first = host.dynamic(n)?;
        self.dynamic.push((heap, host.id(), first, n));
        self.dynamic_runs += 1;
        Some(first)
    }

    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        self.dynamic_slab = None;
        self.let_go_tables();
        self.fresh_tables.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }
}

/// An experiment on the title's scissor rectangles (`VICTORY_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`VICTORY_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `VICTORY_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("VICTORY_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The draws dropped since [`take_dropped`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
#[derive(Default)]
struct HeapRanges<T>(Vec<Option<(T, u64, u64)>>);

/// Whether the heap buffer pass runs once a frame for each view heap a list
/// binds, not once for all of them, and a list holds each heap's table of
/// strides by its own key (`VICTORY_SWEEP_PER_HEAP=1`, from codec-d/cool_fox
/// c64fc9b4; off by default).
fn sweep_per_heap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP_PER_HEAP").is_some_and(|v| v == "1"))
}

/// What the heap buffer pass keeps of a view heap, on the heap
/// ([`crate::descriptor::host::HostHeap`]), so that a heap made where one was
/// let go starts afresh (codec-d/cool_fox c64fc9b4).
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: HeapRanges<std::sync::Arc<crate::shadow::Shadow>>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
}

impl Default for BufferSweep {
    fn default() -> Self {
        Self { passes: 0, ranges: HeapRanges(Vec::new()), unwatched: Default::default() }
    }
}

impl<T> HeapRanges<T> {
    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot = slot as usize;
        if range.is_none() && slot >= self.0.len() {
            return;
        }
        if slot >= self.0.len() {
            self.0.resize_with(slot + 1, || None);
        }
        self.0[slot] = range;
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        self.0.iter_mut().skip(part as usize).step_by(parts as usize).for_each(|r| *r = None);
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.0.iter().flatten()
    }
}

#[cfg(test)]
mod dynamic_slab_tests {
    use super::State;
    use crate::descriptor::host::HostHeap;

    /// The slots a list holds, as (first, count), in the order taken.
    fn held(state: &State) -> Vec<(u32, u32)> {
        state.dynamic.iter().map(|&(_, _, first, n)| (first, n)).collect()
    }

    /// Without `VICTORY_DYNAMIC_SLAB` each table has its own run, as before.
    #[test]
    fn without_a_slab_each_table_takes_its_own_slots() {
        let Some(host) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let mut state = State::default();
        let a = state.take_dynamic_in(0, 0x1000, &host, 3).unwrap();
        let b = state.take_dynamic_in(0, 0x1000, &host, 1).unwrap();
        assert_eq!(held(&state), [(a, 3), (b, 1)]);
        assert!(state.dynamic_slab.is_none());
        // (The heap at 0x1000 is no registered heap: the state's drop frees
        // nothing, and the host heap goes with the test.)
    }

    /// With it, tables are cut from one run until one does not fit; a table
    /// bigger than a run, and one for another heap, do not take from it.
    #[test]
    fn tables_are_cut_from_runs_of_the_slabs_size() {
        let Some(host) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let free = || host.free_slots();
        let whole = free();
        let mut state = State::default();
        let a = state.take_dynamic_in(8, 0x1000, &host, 3).unwrap();
        let b = state.take_dynamic_in(8, 0x1000, &host, 3).unwrap();
        assert_eq!(b, a + 3, "the second table follows the first in the run");
        assert_eq!(held(&state), [(a, 8)], "the list holds the run whole");
        assert_eq!(free(), whole - 8);
        // Two slots left: a table of three starts a new run.
        let c = state.take_dynamic_in(8, 0x1000, &host, 3).unwrap();
        assert!(c >= a + 8 || c + 8 <= a, "a run of its own: {c} beside {a}");
        assert_eq!(held(&state), [(a, 8), (c, 8)]);
        // The new run serves on: its fourth and fifth slot.
        assert_eq!(state.take_dynamic_in(8, 0x1000, &host, 2), Some(c + 3));
        // A table bigger than a run has slots of its own, and the run stays.
        let big = state.take_dynamic_in(8, 0x1000, &host, 20).unwrap();
        assert_eq!(held(&state), [(a, 8), (c, 8), (big, 20)]);
        assert_eq!(state.take_dynamic_in(8, 0x1000, &host, 1), Some(c + 5));
        // Another title heap: never from this heap's run.
        let other = state.take_dynamic_in(8, 0x2000, &host, 1).unwrap();
        assert!(other >= c + 8 || other < c, "{other} outside the run at {c}");
        assert_eq!(free(), whole - 8 - 8 - 20 - 8);
        // No table shares a slot with another.
        let mut tables = [(a, 3), (b, 3), (c, 3), (c + 3, 2), (big, 20), (c + 5, 1), (other, 1)];
        tables.sort_unstable();
        assert!(tables.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "{tables:?}");
        // Given back as the list's end does: every slot is free again.
        host.release_all(state.dynamic.iter().map(|&(_, id, first, n)| (id, first, n)));
        assert_eq!(free(), whole);
    }

    /// A list that has run gives everything back at once, its run with the
    /// tables cut from it, and cuts no table from that run afterwards.
    #[test]
    fn a_list_that_has_run_holds_no_slots_and_no_run() {
        let Some(host) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let mut state = State::default();
        let a = state.take_dynamic_in(8, 0x1000, &host, 3).unwrap();
        state.take_dynamic_in(8, 0x1000, &host, 20).unwrap();
        assert_eq!(held(&state).len(), 2);
        state.tables_done();
        assert!(held(&state).is_empty() && state.dynamic_slab.is_none());
        // (0x1000 is no registered heap, so the host heap still counts the
        // slots as taken: the next table must not be cut from the old run.)
        let b = state.take_dynamic_in(8, 0x1000, &host, 3).unwrap();
        assert!(b >= a + 8 || b + 8 <= a, "a run of its own after the list ran: {b} beside {a}");
        // Done twice: nothing more to give.
        state.tables_done();
        state.tables_done();
        assert!(held(&state).is_empty());
    }

    /// When the heap has no run of the slab's size left, a table still gets
    /// slots of its own if there are that many.
    #[test]
    fn a_table_gets_its_own_slots_when_no_run_is_left() {
        let Some(host) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        // All but 6 slots taken, in two pieces (a run has no more than the
        // heap's dynamic slots).
        let dynamic = host.free_slots();
        let half = (dynamic - 6) / 2;
        let (x, y) = (host.dynamic(half).unwrap(), host.dynamic(dynamic - 6 - half).unwrap());
        let mut state = State::default();
        let a = state.take_dynamic_in(8, 0x1000, &host, 4).expect("four of the six left");
        assert_eq!(held(&state), [(a, 4)]);
        assert!(state.dynamic_slab.is_none(), "no run was had");
        assert_eq!(state.take_dynamic_in(8, 0x1000, &host, 4), None, "two left");
        assert_eq!(state.take_dynamic_in(8, 0x1000, &host, 2).map(|_| held(&state).len()), Some(2));
        host.release_all([(host.id(), x, half), (host.id(), y, dynamic - 6 - half)].into_iter());
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges(Vec::new());
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.0[slot as usize].is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges(Vec::new()));
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a texture found changed after its upload with nothing to tell
/// of it is kept live: looked at every frame, fingerprinted whole
/// (`VICTORY_LIVE_TEXTURES=0`: backs off along [`RECHECK_FRAMES`] as
/// before). A TV's news video showed a colour ghost of an earlier frame:
/// its luma and chroma planes each waited 12-44 frames on their own count.
fn live_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIVE_TEXTURES").is_none_or(|v| v != "0"))
}

/// Unchanged looks in a row after which a live slot goes back to the plain
/// looks: some seconds at the world's frame rate.
const LIVE_LOOKS: u8 = 120;

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// Slots whose texture had a staging buffer that did not hold the levels
/// the slot shows, or was of an older copy: uploaded here now
/// (`VICTORY_TABLED_LEVELS=0`: counted, and taken as uploaded as before).
pub(crate) static HEAP_TEXTURES_TABLED_SHORT: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_TABLED_LEVELS=0`: a slot picked by index counts as uploaded by
/// table draws whenever its texture has a staging buffer, whatever levels
/// that holds (as before).
fn tabled_levels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLED_LEVELS").is_none_or(|v| v != "0"))
}
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, and the frames the oldest due one has waited.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
/// Outside buffer objects a root view's copy is its 4 MiB window
/// (`crate::shadow::find_root`; `VICTORY_ROOT_REACH_MB` lets it run on).
fn root_view(list: &HostList, address: u64, srv: bool, compute: bool, p: &HostPipeline) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let shadow = crate::shadow::find_root(address)?;
    root_window(&shadow, address, usize::from(srv), compute, p);
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if !srv {
        direct_note(if gpu % 256 == 0 { DirectNote::RootBound } else { DirectNote::RootCopied });
    }
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

/// The programs of `p` for the log: the names the title's build left in
/// them, else their digests. Only for lines said a few times.
fn program_names(p: &HostPipeline) -> String {
    #[cfg(feature = "diagnostics")]
    {
        let names: Vec<&str> = p.stages.iter().filter_map(|s| s.shader.name()).collect();
        if !names.is_empty() {
            return names.join(" + ");
        }
    }
    p.name.clone()
}

/// A root view of `kind` (0 constant buffer, 1 shader resource, 2 unordered)
/// bound to `shadow` at `address`: counted if that is a window outside
/// buffer objects (`crate::shadow::root_window`), and the first 32 with
/// under 64 KiB left are told with their programs.
fn root_window(shadow: &crate::shadow::Shadow, address: u64, kind: usize, compute: bool, p: &HostPipeline) {
    if let Some(left) = crate::shadow::root_window(shadow, address, kind + 3 * usize::from(compute)) {
        let (start, len) = shadow.span();
        tracing::info!(
            address = format_args!("{address:#x}"),
            left,
            window = format_args!("{start:#x}+{len:#x}"),
            kind = ["CBV", "SRV", "UAV"][kind.min(2)],
            compute,
            programs = %program_names(p),
            "a root view bound near the end of its window outside buffers: a read past the window's end does not read the title's next bytes"
        );
    }
}

/// A draw under a sample mask of the title's that leaves samples out
/// (OMSetSampleMaskX, which the host does not get: the draw covers every
/// pixel where the console's covers one, two or three of each 2x2 quad).
/// Counted by mask; the first 64 pairs of mask and pipeline are told with
/// their programs. A lock only until those 64 are told.
fn masked_draw(mask: u64, p: &HostPipeline) {
    use std::sync::atomic::{AtomicBool, AtomicU64};
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    static FULL: AtomicBool = AtomicBool::new(false);
    static TOLD: std::sync::Mutex<Option<std::collections::HashSet<(u64, usize)>>> = std::sync::Mutex::new(None);
    let n = DRAWS.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() && n >= 1024 {
        tracing::info!(draws = n, "draws under a sample mask that leaves samples out (OMSetSampleMaskX, not applied), since the start");
    }
    if FULL.load(Ordering::Relaxed) {
        return;
    }
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let told = told.get_or_insert_with(Default::default);
    if told.len() >= 64 {
        FULL.store(true, Ordering::Relaxed);
        return;
    }
    if told.insert((mask, p.pso.as_raw() as usize)) {
        tracing::info!(
            mask = format_args!("{mask:#018x}"),
            frame = crate::frame::current(),
            programs = %program_names(p),
            "a draw under a sample mask that leaves samples out (OMSetSampleMaskX, not applied): it covers every pixel here"
        );
    }
}

/// A draw or dispatch read through its tables a slot null because its view
/// is a placed shader view of a texture at address 0: counted, and the first
/// 16 told with their programs.
fn zero_null_read(p: &HostPipeline, compute: bool) {
    use crate::descriptor::host::ZERO_NULL_READS;
    let n = ZERO_NULL_READS.fetch_add(1, Ordering::Relaxed);
    if n < 16 {
        tracing::info!(
            compute,
            programs = %program_names(p),
            "a draw reads through a table a slot left null (a placed shader view of a texture at address 0): it reads zeros there"
        );
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

/// Whether the table at `table`, of `group`, holds a view its shader is
/// shown as the unsigned twin (`TableGroup::half_shown`), so that it must be
/// made afresh. A view at a half place whose values the console converts to
/// and from halves (wider or normalised channels) is logged once: its
/// integers go unconverted. The first twin shown is logged once too.
fn halves_shown(group: &TableGroup, table: u64) -> bool {
    let mut shown = false;
    for &k in &group.halves {
        let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) else {
            continue;
        };
        if group.half_shown(k, &view).is_some() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    slot = group.slot,
                    descriptor = k,
                    "a shader that moves halves through a table is shown a 16-bit float or signed buffer view as its unsigned twin"
                );
            });
            shown = true;
        } else if let Some(format) = crate::descriptor::host::half_inexact(&view) {
            once!(
                format,
                "a shader moves a buffer's 16-bit channels as integers through a view whose values the console converts: they are read and written unconverted"
            );
        }
    }
    shown
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched } = &mut *kept;
    let changed = host.buffer_changes();
    let all = *passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread());
    let slots = if all {
        ranges.0.clear();
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        ranges.forget_part(part, parts);
        let mut slots = host.buffer_slots_of::<{ HEAP_ROUND as u32 }>(part);
        slots.extend(changed);
        slots
    } else {
        changed
    };
    *passes += 1;
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let look = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let view = host.mirror(index, heap.handle(index)?, true)?;
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    // Some slots at a time, on several threads.
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index))).collect();
        // (After each piece while the device lives: a cheap query.)
        if alive
            && let Some(why) = crate::descriptor::host::device_removed()
            && !GONE.swap(true, Ordering::Relaxed)
        {
            let last: Vec<String> = parts[n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, "the host device went while buffer views of the heap were made; perhaps one of: {last:#?}");
            crate::host::log_removal_context();
        }
        let _ = found[n].set(looked);
    });
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Per host copy, the span its picked views cover.
    let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
    let mut views = 0u32;
    for (shadow, from, to) in ranges.ranges() {
        views += 1;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let span = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
        span.1 = span.1.min(*from);
        span.2 = span.2.max(*to);
    }
    let bytes: u64 = spans.values().map(|s| s.2 - s.1).sum();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    let mut found = Vec::with_capacity(spans.len());
    let mut next_unwatched = std::collections::HashMap::new();
    for (shadow, from, to) in spans.values() {
        if every > 1 && shadow.unwatched() {
            let id = shadow.id();
            if let Some(&(last, low, high)) = unwatched.get(&id)
                && frame >= last && frame - last < every && low <= *from && *to <= high
            {
                next_unwatched.insert(id, (last, low, high));
                continue;
            }
            next_unwatched.insert(id, (frame, *from, *to));
        }
        found.push((shadow.clone(), *from, (*to).min(*from + shadow.left(*from))));
    }
    *unwatched = next_unwatched;
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies = spans.len(),
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        *self = State::default();
        self.pipeline = pipeline as usize;
        if crate::host::keep_room() {
            self.take_room();
        }
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        // The console puts the pipeline's own sample mask back
        // (`crate::pipeline::quad`).
        if crate::pipeline::quad::on() {
            self.sample_mask = None;
        }
    }

    /// A host compute library bound its own pipeline, root signature and heaps.
    pub(crate) fn external_compute(&mut self) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [usize::MAX; 2];
        self.host_heaps_set = false;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        set(self.roots(compute), slot, Root::View(address));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = VertexView::default();
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        self.index = view.copied().unwrap_or_default();
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `VICTORY_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            crate::texback::census(record.resource, "target");
            // A target of a kind the title reads on the CPU: copied back
            // when the list closes, as what shaders store is.
            list.texture_written(record.resource);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            crate::texback::census(record.resource, "depth");
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("VICTORY_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        let rtvs: Vec<_> = views.iter().map(|(texture, desc)| host.rtv(*texture, desc.as_ref())).collect();
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    /// The title's OMSetSampleMaskX (16 samples for each pixel of a 2x2
    /// quad): kept so that draws under a mask that leaves samples out can be
    /// named (`masked_draw`), and with `VICTORY_SAMPLE_MASK=1` applied to
    /// them ([`State::quad_masked`]).
    pub(crate) fn set_sample_mask(&mut self, mask: u64) {
        self.sample_mask = Some(mask);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the tables made in
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay_after_cut(&mut self, list: &HostList) {
        // Tables made from here on are this part's ([`made_before_a_cut`]).
        self.part = self.part.wrapping_add(1);
        self.replay(list);
    }

    /// What the title set so far, set again on the host list (after a cut,
    /// [`State::replay_after_cut`], or after a pass of ours took it,
    /// `VICTORY_PLANE_NOW`).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use victory_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        // Only a pixel shader in the quad sample mask's form reads it, in the
        // second pipeline `quad_masked` picked for this draw.
        if kind == victory_shader::emit::USER_QUAD_MASK {
            return self.quad_pixels;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`).
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        // (What it may write: its root views of unordered access.)
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// The host pipeline a draw of `p` under the title's quad sample `mask`
    /// (not all ones) runs with `VICTORY_SAMPLE_MASK=1`: the title
    /// pipeline's second one, whose pixel shader discards the pixels of each
    /// quad the mask leaves out, given the four pixels' bits; `p` itself
    /// where the mask leaves no pixel out, and (counted) while that pipeline
    /// is being made, for a pipeline without a pixel shader and for one whose
    /// second pipeline was not made (`crate::pipeline::quad`).
    fn quad_masked<'a>(&mut self, p: &'a HostPipeline, mask: u64) -> &'a HostPipeline {
        use crate::pipeline::quad;
        let (bits, exact) = quad::pixels(mask, p.samples);
        if bits == 0b1111 {
            quad::counted(None, bits, exact);
            return p;
        }
        let variant = crate::pipeline::quad_pipeline(self.pipeline as This);
        quad::counted(Some(&variant), bits, exact);
        match variant {
            quad::Variant::Masked(masked) if masked.mesh == p.mesh => {
                self.quad_pixels = bits;
                masked
            }
            _ => p,
        }
    }

    /// Whether the compute views the formula pass's second pipeline was
    /// translated for are bound with their formats
    /// (`crate::pipeline::host::formula_views_fit`). The first time they are
    /// not, says what is bound there instead.
    fn formula_views_bound(&self) -> bool {
        let view = |slot: u8, dword: u32| match self.roots_ref(true).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let fit = crate::pipeline::host::formula_views_fit(view);
        if !fit {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                let found: Vec<_> = crate::pipeline::host::FORMULA_TABLE
                    .iter()
                    .map(|b| view(b.slot, b.offset_dwords).as_ref().and_then(crate::descriptor::host::uint16_components))
                    .collect();
                tracing::info!(
                    hash = crate::pipeline::host::FORMULA_HASH,
                    ?found,
                    "the face formula pass runs its plain pipeline: its views are not the 16-bit integer ones it was made for"
                );
            });
        }
        fit
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        let p = match self.sample_mask {
            Some(mask) if mask != u64::MAX && crate::pipeline::quad::on() => self.quad_masked(p, mask),
            _ => p,
        };
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        // Vertex buffers the input layout reads.
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                StrideInBytes: v.stride,
            };
        }
        // SAFETY: an open list; the views name live host buffers.
        unsafe {
            if count > 0 {
                l.IASetVertexBuffers(0, Some(&views[..count]));
            }
        }
        if indexed {
            let v = self.index;
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
        }
        const RENDER_TARGET: u32 = 0x4;
        for &t in &self.targets {
            crate::list::ensure_state(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(self.depth as This, false, true);
            // A view that writes neither plane keeps the texture readable:
            // the depth read state, together with the shader read states
            // if this draw's shaders read the same texture (the write state
            // put it out of the state those views need, and a move to it
            // and back for every such draw).
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            crate::list::ensure_state(list, self.depth as This, state);
            // The depth target's own plane was drawn just now, after the
            // draw was bound (`VICTORY_PLANE_NOW`): its state again, and
            // the draw prepared from the start.
            if list.take_title_state_lost() && !self.rebinding {
                return self.bind_again(list, |s| s.prepare_for(list, indexed, mesh));
            }
        }
        true
    }

    /// After a pass of ours took the title's state in the middle of binding
    /// a draw (`VICTORY_PLANE_NOW`): the title's state set again, and `bind`
    /// run once more from the start. It finds that plane up to date; if it
    /// draws another's (a table the first run had not reached yet), once
    /// more, so the draw never runs with our pass's state.
    fn bind_again(&mut self, list: &HostList, mut bind: impl FnMut(&mut Self) -> bool) -> bool {
        self.rebinding = true;
        // (Each run brings at least one plane up to date; a draw reads few.)
        let mut bound = None;
        for _ in 0..8 {
            self.replay(list);
            let ran = bind(self);
            if !list.take_title_state_lost() {
                bound = Some(ran);
                break;
            }
        }
        self.rebinding = false;
        // Never bound with the title's state: not drawn at all, and the
        // next draw sets the title's state again.
        bound.unwrap_or_else(|| {
            once!("a draw whose depth planes were drawn again and again is dropped");
            self.replay(list);
            false
        })
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        // A pass of ours since the last draw (a depth plane drawn for a
        // copy's use, `VICTORY_PLANE_NOW`): the title's targets, viewports
        // and the rest again.
        if list.take_title_state_lost() {
            self.replay(list);
        }
        let l = &list.list;
        crate::resource::cast::bound();
        if !compute
            && let Some(mask) = self.sample_mask
            && mask != u64::MAX
            && crate::shadow::leads()
        {
            masked_draw(mask, p);
        }
        // Textures picked by index, before anything asks for them.
        self.early_textures(list, p, compute);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        // (`VICTORY_FALLBACK_HEAPS=1`, codec-d/cool_fox 641835a4: a host
        // heap of one slot for one the title did not set; else only those it
        // set, as before.)
        let fallback = crate::host::fallback_heaps();
        if (fallback && !self.host_heaps_set) || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if fallback && view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if fallback && sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            let mut heaps: Vec<Option<ID3D12DescriptorHeap>> = Vec::with_capacity(2);
            if let Some(h) = view_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if let Some(h) = sampler_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if !heaps.is_empty() {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps) };
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            self.host_roots = [0; 2];
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
        }
        // The formula pass's second pipeline, only where the views it was
        // translated for are bound with their formats; else the plain one.
        let pso = match &p.formula {
            Some(formula) if compute && self.formula_views_bound() => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        hash = crate::pipeline::host::FORMULA_HASH,
                        "the face formula pass runs its integer pipeline (VICTORY_FORMULA_INTEGER=0: not)"
                    );
                });
                formula
            }
            _ => &p.pso,
        };
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(pso) };
            self.host_pipeline = pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, pso, &p.root);
        }
        ZERO_READ.set(false);
        for stage in &p.stages {
            let t = stage.translated();
            STORES.set(t.stores);
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            let made = self.tables(list, &t.tables, compute);
            STORES.set(true);
            // A depth plane this draw reads was drawn just now
            // (`HostList::twin_use`, `VICTORY_PLANE_NOW`): our pass took the
            // pipeline, root signature, heaps, targets and the rest set
            // above. The title's again, and bound from the start (the plane
            // is up to date then, and nothing draws it again).
            if list.take_title_state_lost() && !self.rebinding {
                return self.bind_again(list, |s| s.bind(list, p, compute));
            }
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!("a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if stage.shader.ambient.is_some() || stage.shader.probe.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, t, compute, use_) else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                // (Kept only with device-removed data: nothing per bind without it.)
                if crate::host::dred_on() || crate::host::dred_light() {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe {
                    if compute {
                        l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    } else {
                        l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    }
                }
            }
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false, p) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased, p) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = root_view(list, address, srv, compute, p) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, m.faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, m.faults);
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                let writes = if !writes {
                    RootWrites::No
                } else if !write_skip() || !written_views() || t.host.written.root(slot) {
                    RootWrites::Yes
                } else {
                    RootWrites::NotThisView
                };
                if !self.root_uav(list, address, param, compute, writes, p) {
                    return false;
                }
            }
        }
        if ZERO_READ.replace(false) {
            zero_null_read(p, compute);
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes` [`RootWrites::Yes`], what the shader
    /// stored is copied back into title memory when the list has run. False
    /// if the draw must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: RootWrites,
        p: &HostPipeline,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        // (Not `self.pipeline` in the closure: `take_dynamic` below borrows
        // the state while the closure lives.)
        #[cfg(feature = "diagnostics")]
        let pipeline = self.pipeline;
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            root_window(s, a, 2, compute, p);
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            match writes {
                RootWrites::Yes => {
                    #[cfg(feature = "diagnostics")]
                    crate::host::wide_write(a, len, pipeline);
                    crate::gpu_ro::shader_writes(s, list, a, len);
                }
                RootWrites::NotThisView => {
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::copystat::add(crate::copystat::C::RootViewWritesLeftOut, 1);
                        crate::copystat::add(crate::copystat::C::RootViewWritesLeftOutBytes, len);
                    }
                }
                RootWrites::No => {}
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = self.take_dynamic(key.0, host, 1) else {
                    return false;
                };
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
        p: &HostPipeline,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // A view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        let (index, shadow) = match self.root_srv_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| crate::shadow::find_root(a).map(|s| (a, s)));
                let Some(index) = self.take_dynamic(key.0, host, 1) else {
                    return false;
                };
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`victory_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at(index, &s.buffer, offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                (index, shadow)
            }
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        if let Some((a, s)) = &shadow {
            root_window(s, *a, 1, compute, p);
            s.refresh(list, *a, s.left(*a));
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // One key per list, as textures have: no title resource is there.
        // (`VICTORY_SWEEP_PER_HEAP=1`, codec-d/cool_fox c64fc9b4: one per
        // heap's table of strides, whose GPU address is aligned; tagged so it
        // is not a title resource's.)
        const ONCE: usize = usize::MAX - 0x5e;
        let per_heap = sweep_per_heap();
        if !list.first_use(if per_heap { gpu as usize | 1 } else { ONCE }) {
            return Some(gpu);
        }
        // With `VICTORY_SWEEP_FIRST` the pass's refreshes go to the first
        // such list submitted in a frame, whichever began it; diagnostics
        // builds count how often that is another list either way.
        if !per_heap && crate::host::aside::on() && (cfg!(feature = "diagnostics") || crate::host::aside::sweep_first()) {
            list.picks_from(std::ptr::from_ref(heap) as usize);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        let last = if per_heap { &host.buffer_frame } else { &FRAME };
        if last.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(at, move || {
                crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host()
                        .filter(|h| !per_heap || h.strides_gpu() == Some(gpu))
                        .map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame) {
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        self.heap_textures(list, heap, host);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// The title slots a draw of the title's bake can pick textures from.
    ///
    /// The bake programs (`PS_BakeDecorations_*`, `PS_DecorationBlend_*`,
    /// from their native code) name no texture in a table: the skin's own
    /// texture is the heap slot at byte 0x20 of the constants at table 1,
    /// and each decoration's textures are slots named in its record of the
    /// structured buffer at table 1 (304 bytes a record), the records from
    /// the one the constants hold at 0x78 to the one at 0x7c. So: every
    /// word of the draw's constants (root and table) and of the records of
    /// its buffers that is the number of a slot holding a texture view. The
    /// records of a buffer are those the constants' words at 0x78 and 0x7c
    /// name when they make a range of a few records inside it; else its
    /// first 64 KiB. A word that is a slot number by chance costs one look
    /// at that texture's memory (and its upload if the card's copy is not
    /// what that memory holds).
    fn bake_sources(&self, p: &HostPipeline, heap: &crate::descriptor::Heap) -> Vec<u32> {
        const MOST_BYTES: u64 = 64 << 10;
        let read = |address: u64, len: u64, words: &mut Vec<u32>| {
            let mut bytes = vec![0u8; (len.min(MOST_BYTES) as usize) & !3];
            if !bytes.is_empty() && crate::host::read_into(address as *const u8, &mut bytes) {
                words.extend(bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])));
            }
        };
        let roots = self.roots_ref(false);
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = roots.get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut words = Vec::new();
        // (Vertex or mesh stage, then the pixel stage: the one that samples.)
        let last = p.stages.len().saturating_sub(1);
        for (i, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            // Constants first: they say which records the buffers' are.
            let mut range = None;
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv) {
                let Some(View::Constant(address, size)) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let from = words.len();
                read(address, u64::from(size), &mut words);
                range = bake_record_range(&words[from..]).or(range);
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Constants) {
                if let Some(Root::Constants(constants)) = roots.get(usize::from(u.slot)) {
                    words.extend_from_slice(constants);
                }
            }
            // The pixel stage's buffers alone: a mesh stage's are vertices and
            // meshlets, whose small integers would name slots by the hundred.
            if i != last {
                continue;
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some((address, len)) = entry(u.slot, u.table_offset_dwords)
                    .as_ref()
                    .and_then(crate::descriptor::host::buffer_range)
                else {
                    continue;
                };
                let stride = u64::from(u.stride);
                match range {
                    Some((first, end)) if stride > 0 && u64::from(end) * stride <= len => {
                        let at = u64::from(first) * stride;
                        read(address + at, u64::from(end - first) * stride, &mut words);
                    }
                    _ => read(address, len, &mut words),
                }
            }
        }
        bake_candidates(words, |w| {
            heap.handle(w)
                .and_then(crate::descriptor::view)
                .as_ref()
                .is_some_and(crate::descriptor::host::is_texture_view)
        })
    }

    /// Before a draw of the title's bake: every slot it can pick a texture
    /// from ([`State::bake_sources`]) shows that texture as title memory
    /// holds it now, whatever the pass over the queue got to. That pass
    /// serves due slots newest write first within a budget, refuses new
    /// host copies while the card has no room (and holds such slots back
    /// for about four seconds), and does not look at a slot it served
    /// before unless something told of a change: a bake that ran with one
    /// of its sources missed baked that slot's stand-in (another texture of
    /// the same kind, `VICTORY_KEEP_SHOWN`) or the texture's old bytes, for
    /// good. Here, a source whose host slot is not made from its present
    /// view, or whose host copy was not filled from the bytes its memory
    /// holds now (`crate::texture::unchanged`), is uploaded on `list`
    /// (the bake's own, ahead of the draw, as the pass records its
    /// uploads) whatever the card's room and the pass's budget, and its
    /// slot made from that view ([`HostHeap::mirror`], as the pass before
    /// a bake makes its slots). Returns the counts for the line
    /// ([`BAKE_SOURCES`]). `VICTORY_BAKE_SOURCES=0`: not done (only the
    /// pass, as before).
    ///
    /// [`HostHeap::mirror`]: crate::descriptor::host::HostHeap::mirror
    fn bring_bake_sources(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
    ) -> Option<[u64; BAKE_SOURCE_COUNTS]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_SOURCES").is_none_or(|v| v != "0")) {
            return None;
        }
        let mut n = [0u64; BAKE_SOURCE_COUNTS];
        n[0] = 1;
        // Makes the slot from its present view; counts it when the slot
        // still shows something else after (held back for lists sent
        // before the texture was made).
        let publish = |index: u32, handle: u64, n: &mut [u64; BAKE_SOURCE_COUNTS]| {
            let _ = host.mirror(index, handle, true);
            if !host.texture_slot_made_from(index, handle) {
                n[9] += 1;
            }
        };
        for index in self.bake_sources(p, heap) {
            let Some(handle) = heap.handle(index) else { continue };
            let Some((view, _key)) = host.prepare_bake_slot(index, handle) else { continue };
            n[1] += 1;
            let placed = crate::descriptor::host::placed_texture(&view);
            let resource = match placed.as_ref().or(Some(&view)) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => continue,
            };
            let mut first = 0;
            if let View::Placed(false, desc_words, desc) = &view {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(desc_words, first).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    // Not there (yet): what the console reads there is no
                    // texture either.
                    n[6] += 1;
                    continue;
                }
            }
            let shown = host.texture_slot_made_from(index, handle);
            let had_copy = crate::resource::made_copy(resource).is_some();
            let Some(texture) = crate::resource::host_resource(resource) else {
                // The host refused it (its creation failed).
                bake_source_failed(index, &view, "the host has no resource for it");
                n[8] += 1;
                continue;
            };
            if !crate::texture::title_written(texture) || crate::texture::host_wrote(resource as usize) {
                // A texture the host renders to, writes or copied into: its
                // contents are the host's own; the slot only has to show it.
                if shown {
                    n[2] += 1;
                } else {
                    n[5] += 1;
                    publish(index, handle, &mut n);
                }
                continue;
            }
            if shown && crate::texture::unchanged(resource, first) {
                n[2] += 1;
                continue;
            }
            // Why it is not what the bake must read: the slot shows
            // another view; the texture has no host copy yet; its host copy
            // holds other bytes than its memory now.
            n[if !shown { 3 } else if !had_copy { 4 } else { 7 }] += 1;
            let was_staged = crate::texture::is_staged(resource);
            let _ = crate::residency::take_staging_deferred();
            // (No shader's: whatever writes, as the pass does.)
            readable(list, ResourceType::Srv, &view, true);
            let deferred = crate::residency::take_staging_deferred();
            let refused = crate::residency::upload_refused();
            let failed = deferred || refused;
            if failed {
                bake_source_failed(
                    index,
                    &view,
                    if deferred { "its staging buffer was deferred" } else { "uploads are refused for a moment after the host ran out of memory" },
                );
            }
            if !was_staged {
                crate::texture::unstage(resource);
            }
            if failed {
                n[8] += 1;
                continue;
            }
            if !shown {
                publish(index, handle, &mut n);
            }
        }
        Some(n)
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. The uploads are recorded into `list` ahead
    /// of the draw being bound, as the world's pass records them.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let bake = bake_ms > 0 && p.stages.iter().any(|s| bake_program(&s.shader, false));
        // A draw whose sources are brought up to date after the pass,
        // whatever the pass did ([`State::bring_bake_sources`]).
        let sources = bake_ms > 0 && p.stages.iter().any(|s| bake_program(&s.shader, true));
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        let first = FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
        if bake && left == 0 {
            note_bake_without_pass(frame);
        }
        let budget = if bake && left > 0 {
            // What a bake may read must be there now: up to 2 GiB.
            Some((left, 2 << 30))
        } else if first && early_ms > 0 {
            Some((early_ms, 64 << 20))
        } else {
            None
        };
        if budget.is_none() && !sources {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        let bake = bake && left > 0;
        let mut budget = budget;
        if bake && !first && bake_exact() {
            let (writes, noted) = host.texture_news();
            if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                budget = None;
            }
        }
        if let Some(budget) = budget {
            let began = std::time::Instant::now();
            self.early_pass(list, heap, host, frame, budget, bake);
            if bake {
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
        }
        if sources {
            let began = std::time::Instant::now();
            // Whatever the pass got to: the slots this very draw picks from
            // are what title memory holds (uploading with `BAKING`, as the
            // pass before a bake does, on the list ahead of the draw).
            crate::texture::BAKING.set(bake_exact());
            let n = self.bring_bake_sources(list, p, heap, host);
            crate::texture::BAKING.set(false);
            if let Some(n) = n {
                note_bake_sources(frame, n);
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
        }
    }

    /// The texture pass of [`State::early_textures`], with its budget
    /// (milliseconds, bytes); `bake`: the larger one before a bake draw.
    fn early_pass(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        budget: (u64, u64),
        bake: bool,
    ) {
        let n = EARLY_TEXTURE_PASSES[usize::from(bake)].fetch_add(1, Ordering::Relaxed) + 1;
        if bake && n.is_power_of_two() {
            let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
            tracing::info!(
                frame,
                bakes = n,
                queued_at_the_last_pass = slots,
                due_at_the_last_pass = due,
                uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                "a draw of the title's decoration bake: textures picked by index are uploaded first (VICTORY_BAKE_TEXTURES_MS=0: not)"
            );
        }
        PASS_BUDGET.set(Some((budget.0, budget.1, bake)));
        crate::texture::BAKING.set(bake && bake_exact());
        self.heap_textures(list, heap, host);
        crate::texture::BAKING.set(false);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return;
        }
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                // (`VICTORY_RESIDENCY=1` with 32 GiB of RAM or less: 128 MiB.)
                if crate::residency::limited_host_ram() { base.min(128 << 20) } else { base }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let mut room = crate::resource::room(memory);
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room {
            HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
            once!("textures picked by index: the card has no room for more; they wait");
        }
        let mut refused = 0;
        // Room again: the slots held back while the card was full are due
        // now (`full_card_pass`).
        if room {
            host.texture_slots_room(frame);
        }
        // Slots whose texture's memory the runtime mapped, unmapped or
        // wrote since the last pass are due again.
        host.texture_slots_remapped(frame);
        host.texture_slots_short(frame);
        // The slots of textures whose first level with memory (levels on
        // demand), or whose host copy for one with more levels, changed since
        // the last pass are made again from it; those whose new view's upload
        // has run are made from that.
        host.texture_views_remade();
        host.texture_slots_flip();
        // And with room, the textures whose upload left a held level
        // without the card's memory are uploaded again.
        if room {
            host.texture_slots_waiting(frame);
        }
        let baking = crate::texture::BAKING.get();
        let (mut due, census) = host.texture_slots_due(frame, if baking { 1 << 16 } else { 4096 });
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            let known: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
            static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
            let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
            let (ahead, _) = host.texture_slots_due(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
            due.extend(ahead.into_iter().filter(|(index, _)| !known.contains(index)));
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        // Where the card's memory is, and what the due slots would need
        // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        Self::card_accounting(heap, host, frame, room);
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        // (`took` is since the last pass, of any heap and list: several a
        // frame, so this was often 256 frames, 13-18 s at 14-20 frames a
        // second; `VICTORY_TEXTURE_LOOK_MS` counts by the frame's time.)
        let most = match look_ms() {
            Some(ms) => (ms / frame_ms(frame, now)).clamp(1, 256),
            None => (4000 / took).clamp(16, 256),
        };
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // (`VICTORY_RESIDENCY=1`, codec-d/cool_fox: the frame's ceiling while
        // the system is short of memory, after the catch-up and early budgets;
        // not for a bake, which samples its textures at once.)
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            )
        };
        // A frame's runs of the pass (its own and the early ones, not those
        // before a bake) within `VICTORY_TEXSPK_PASS_MS` together
        // ([`texspk_pass_ms`]).
        let frame_pass = !required && !baking && texspk_pass_ms().is_some() && crate::toggled!("VICTORY_TEXSPK");
        let span = match texspk_pass_ms() {
            Some(cap) if frame_pass => {
                if PASS_FRAME.swap(frame, Ordering::Relaxed) != frame {
                    PASS_FRAME_NANOS.store(0, Ordering::Relaxed);
                }
                pass_span_left(span, cap, PASS_FRAME_NANOS.load(Ordering::Relaxed))
            }
            _ => span,
        };
        let began = std::time::Instant::now();
        BAKE_SERVED.store(0, Ordering::Relaxed);
        let mut served = true;
        // For the warning of a bake's pass that left slots
        // ([`note_bake_pass_left`]): how many were due, how many it did not
        // reach, and what ended it.
        let all = due.len();
        let uploaded_before = HEAP_TEXTURES.load(Ordering::Relaxed);
        let mut left = (0, "");
        for (nth, (index, write)) in due.into_iter().enumerate() {
            let out_of_bytes = SPENT.load(Ordering::Relaxed) >= bytes_at_most;
            if out_of_bytes || began.elapsed() > span {
                served = false;
                left = (all - nth, if out_of_bytes { "bytes" } else { "time" });
                break;
            }
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // A slot found changed after its upload stays live (looked at
            // every frame, fingerprinted whole) across its uploads again.
            let mut live = false;
            if let Some((at, len, print, looks, uploaded, was_live)) =
                host.texture_slot_checked(index)
            {
                if crate::texture::fingerprint_for(at, len, was_live) == print {
                    // A look the write tracking brought forward that finds the
                    // memory as uploaded: the look the slot waited for stays at
                    // its frame (`crate::descriptor::host::told`).
                    if host.texture_slot_untold(index, write, frame) {
                        continue;
                    }
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    if was_live {
                        // Unchanged this frame (a 30 fps video between two of
                        // its frames): looked at in the next one again. Backing
                        // off to 12 and 40 frames showed each plane of a TV's
                        // video that late, each on its own count. After
                        // LIVE_LOOKS unchanged looks in a row (the screen is
                        // off) it goes back to the plain looks.
                        if looks < LIVE_LOOKS {
                            let next = frame + 1;
                            let looks = looks + 1;
                            host.texture_slot_recheck(
                                index, write, next, (at, len), print, looks, uploaded, true,
                            );
                        } else {
                            let print = crate::texture::fingerprint(at, len);
                            let next = frame + RECHECK_FRAMES[1];
                            host.texture_slot_recheck(
                                index, write, next, (at, len), print, 1, uploaded, false,
                            );
                        }
                        continue;
                    }
                    match RECHECK_FRAMES.get(usize::from(looks) + 1) {
                        Some(wait) => {
                            host.texture_slot_recheck(
                                index,
                                write,
                                frame + wait,
                                (at, len),
                                print,
                                looks + 1,
                                uploaded,
                                false,
                            )
                        }
                        // `VICTORY_RECHECK_LATE=<frames>`: never done; looked at
                        // again that many frames on, for as long as it is shown.
                        None => match recheck_late() {
                            Some(wait) => {
                                host.texture_slot_recheck(index, write, frame + wait, (at, len), print, looks, uploaded, false)
                            }
                            None => host.texture_slot_done(index, write, None),
                        },
                    }
                    continue;
                }
                if !was_live && usize::from(looks) + 1 >= RECHECK_FRAMES.len() {
                    // Found by a look after the plain ones (`recheck_late`).
                    static LATE: AtomicU64 = AtomicU64::new(0);
                    let n = LATE.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 64 || n.is_power_of_two() {
                        tracing::info!(
                            slot = index,
                            address = format_args!("{at:#x}"),
                            bytes = len,
                            frames_after_upload = frame.saturating_sub(uploaded),
                            finds = n,
                            "a texture picked by index changed after the last of its plain looks (VICTORY_RECHECK_LATE): uploaded again"
                        );
                    }
                }
                if recheck_soon() {
                    again_in = 1;
                }
                live = live_textures();
                // A change the write tracking told of ahead of this look is no
                // change "with nothing to tell of it" (counted by `told`).
                let told = host.texture_slot_told_found(index);
                let n = if told { 0 } else { HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed) };
                if !told && (n < 200 || n.is_multiple_of(1000)) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let mut partly = None;
            let mut there = None;
            if let Some(View::Placed(false, resource, desc)) = heap.handle(index).and_then(crate::descriptor::view) {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(&desc);
                let len = crate::resource::placed_bytes_from(&resource, first).unwrap_or(1);
                let mapped = crate::texture::mapped_bytes(address as *const u8, len as usize);
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    host.texture_slot_restored(index, write, crate::descriptor::host::RESTORED_AWAY);
                    // Streamed out: what the slot showed is let go.
                    host.texture_slot_gone(index);
                    host.texture_slot_later(index, write, frame, most);
                    continue;
                }
                host.texture_slot_here(index);
                there = Some(mapped);
                if mapped < len {
                    if mapped <= host.texture_slot_mapped(index) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        host.texture_slot_later(index, write, frame, most);
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = heap.handle(index).and_then(crate::descriptor::view)
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                host.texture_slot_done(index, write, None);
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            if !room {
                // (Or one whose host copy is made and waits for this upload:
                // `descriptor::host::upload_made_when_full`.)
                let has_its_texture = reupload_when_full()
                    && heap.handle(index).is_some_and(|handle| {
                        host.texture_slot_made_from(index, handle) || host.texture_slot_copy_made(handle)
                    });
                if !has_its_texture {
                    refused += 1;
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        host.texture_slot_held(index, write, frame + most);
                        if refused > 1024 {
                            left = (all - nth - 1, "room");
                            break;
                        }
                    } else if refused > 256 {
                        left = (all - nth - 1, "room");
                        break;
                    }
                    continue;
                }
                let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // (`VICTORY_RESIDENCY=1`: no new host texture or staging while
            // commit is short; after the unmapped slots above were let go.)
            if !crate::residency::admit_texture_pass(required) {
                served = false;
                left = (all - nth, "commit");
                break;
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let shows_other = !baking
                && crate::resource::held_only()
                && heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && crate::descriptor::host::show_after()
                && heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle));
            let view = heap.handle(index).and_then(|handle| {
                if shows_other || late { crate::descriptor::view(handle) } else { host.mirror(index, handle, true) }
            });
            let at_once = || {
                if late && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
            };
            let placed = view.as_ref().and_then(crate::descriptor::host::placed_texture);
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once();
                    host.texture_slot_done(index, write, None);
                    continue;
                }
            };
            // A view read in place by a cast (`crate::resource::cast`): the
            // texture shaders write, as below; no copy of the placed one.
            if let Some(View::Shader(_, desc)) = &placed
                && crate::resource::cast::shown_in_place(resource, desc.map(|d| d[0]))
            {
                if let Some(view) = &view {
                    readable(list, sampled.kind, view, true);
                }
                at_once();
                host.texture_slot_done(index, write, None);
                continue;
            }
            let texture = crate::resource::host_resource(resource);
            let title_fills = texture.is_some_and(crate::texture::title_written);
            if !title_fills {
                at_once();
                // a render target, a depth or unordered access texture: the host's own
                host.texture_slot_done(index, write, None);
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let staged = crate::texture::is_staged(resource);
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            // But only if that buffer holds the levels THIS slot shows, of
            // the copy the texture has now: a table draw stages from its own
            // view's first level, and a slot that shows larger levels of a
            // copy grown since was taken as uploaded with those levels never
            // filled (black close by, right further off, until the slot was
            // written again). `VICTORY_TABLED_LEVELS=0`: as before.
            let tabled = staged && {
                let covers = crate::texture::staged_covers(resource, first);
                if !covers {
                    HEAP_TEXTURES_TABLED_SHORT.fetch_add(1, Ordering::Relaxed);
                }
                covers || !tabled_levels()
            };
            // The host copy holds these very bytes: nothing to upload.
            let same = !tabled && crate::texture::unchanged(resource, first);
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                host.texture_slot_restored(index, write, crate::descriptor::host::RESTORED_SAME);
                if shows_other && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
                // Its bytes are in, or on the way there in a list before.
                if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                    if let Some(handle) = heap.handle(index) {
                        host.texture_slot_show_after(list, index, handle);
                    }
                } else {
                    at_once();
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                match memory {
                    Some((at, len)) => {
                        let print = crate::texture::fingerprint_for(at, len, live);
                        host.texture_slot_recheck(
                            index, write, frame + again_in, (at, len), print, 0, frame, live,
                        );
                    }
                    None => host.texture_slot_done(index, write, again),
                }
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                if let Some(handle) = heap.handle(index) {
                    host.texture_slot_show_ahead(job, index, handle);
                }
                if let Taken::New(job) = ahead {
                    crate::texture::ahead::send(job);
                }
            }
            let late = late && ahead.is_none();
            if let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                let _ = crate::residency::take_staging_deferred();
                // (No shader's: whatever writes, as before.)
                readable(list, sampled.kind, view, true);
                crate::texture::PICKING.set(None);
            }
            // A staging buffer refused or put off (`crate::residency`) leaves
            // the slot due: marking it served would lose its only retry.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                left = (all - nth, "staging");
                break;
            }
            if let Some((since, waited, away)) = host.texture_slot_since(index) {
                use crate::texlate::{Kind, note};
                note(if waited { Kind::Waited } else { Kind::Ready }, since);
                note(Kind::Noticed, away);
            }
            if shows_other && let Some(handle) = heap.handle(index) {
                host.texture_slot_flip(list, index, handle);
            }
            if late && let Some(handle) = heap.handle(index) {
                host.texture_slot_show_after(list, index, handle);
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = crate::descriptor::host::device_removed()
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                return;
            }
            let (bytes, whole) = crate::texture::staged(resource, there.is_none()).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                host.texture_slot_restored(index, write, crate::descriptor::host::RESTORED_TABLED);
                host.texture_slot_done(index, write, again);
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            let memory = if again.is_none() && heap_recheck() {
                crate::texture::staged_memory(resource)
            } else {
                None
            };
            crate::texture::unstage(resource);
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                room = crate::resource::room(crate::host::host().and_then(|h| h.video_memory()));
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            if host.texture_slot_restored(index, write, crate::descriptor::host::RESTORED_UPLOADED) {
                crate::descriptor::host::STALE_KINDS[crate::descriptor::host::RESTORED_BYTES].fetch_add(bytes, Ordering::Relaxed);
            }
            match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len)) => {
                    let print = crate::texture::fingerprint_for(at, len, live);
                    host.texture_slot_recheck(
                        index, write, frame + again_in, (at, len), print, 0, frame, live,
                    );
                }
                None => host.texture_slot_done(index, write, again),
            }
        }
        if baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        if required && (!served || refused > 0) {
            let uploaded = HEAP_TEXTURES.load(Ordering::Relaxed).saturating_sub(uploaded_before);
            note_bake_pass_left(frame, all, left, refused, uploaded, began.elapsed());
        }
        if frame_pass {
            PASS_FRAME_NANOS.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if !served {
                let cut = PASS_CUT.fetch_add(1, Ordering::Relaxed) + 1;
                if cut.is_power_of_two() {
                    tracing::info!(
                        cut,
                        frame,
                        "runs of the pass over textures picked by index stopped with slots left under the frame's cap (VICTORY_TEXSPK_PASS_MS), since the start"
                    );
                }
            }
        }
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: what kind of dispatch `p` is, for the stamps around it.
    #[cfg(feature = "diagnostics")]
    fn stamp_kind(&self, p: &HostPipeline) -> crate::host::rtstamps::Kind {
        use crate::host::rtstamps::Kind;
        if crate::pipeline::is_builder(self.pipeline as This) {
            Kind::Builder
        } else if p.stages.iter().any(|s| s.translated().host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY)) {
            Kind::Walks
        } else {
            Kind::Other
        }
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
            }
        }
        #[cfg(feature = "diagnostics")]
        let chain = self.chain_before(list, p);
        #[cfg(feature = "diagnostics")]
        let stamp = crate::host::rtstamps::before(&list.list);
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        #[cfg(feature = "diagnostics")]
        if stamp.is_some() {
            crate::host::rtstamps::after(&list.list, stamp, self.stamp_kind(p), p.pso.as_raw() as usize, &p.name);
        }
        #[cfg(feature = "diagnostics")]
        if let Some(chain) = chain {
            crate::probe::cull::after(list, chain);
        }
        self.buffers_written();
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on()
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        if p.stages.first().is_some_and(|s| s.shader.probe.is_some()) {
            self.light_probe(list, p, true);
        }
        if let Some(name) = p.stages.first().and_then(|s| s.shader.watched.as_deref()) {
            self.dispatch_views(p, name, [x, y, z]);
        }
    }

    /// Diagnostics (`VICTORY_CULL_PROBE`, [`crate::probe::cull`]): before a
    /// dispatch of a program of the prop culls' chain, in a frame that is
    /// probed, what is copied from the card after it (for a cull, the copies
    /// before it are recorded here). The buffer views its shaders read and
    /// write through tables, as the title described them, are what the
    /// views' host slots are made from (`descriptor/host.rs` `buffer_copy`).
    /// Diagnostics: the host copy behind each buffer view the programs of
    /// graphics pipeline `p` use through a table or as a root view, with
    /// the other copies that hold the same bytes (`crate::probe::said`).
    #[cfg(feature = "diagnostics")]
    fn draw_views(&self, p: &HostPipeline) -> String {
        let mut said = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in t.used.iter().filter(|u| matches!(u.kind, ResourceType::Srv | ResourceType::Uav)) {
                let at = (u.slot, u.table_offset_dwords);
                let text = match (u.root, self.roots_ref(false).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                            continue;
                        };
                        let Some((copy, address, len)) = crate::descriptor::host::buffer_copy(&view) else {
                            continue;
                        };
                        let mut text = format!("{address:#x}+{len:#x} in {}", crate::probe::said(&copy, address, len));
                        // A small buffer: which of the title's dwords are
                        // not 0. (The instanced mesh program puts an
                        // instance on the far plane when its bit is set in
                        // an array of 8,192 bits it reads through one of
                        // these views: read from its console code.)
                        if (0x40..=0x800).contains(&len) && len % 4 == 0 {
                            let mut bytes = vec![0u8; len as usize];
                            crate::host::copy_mapped(bytes.as_mut_ptr(), address as *const u8, bytes.len(), false);
                            let set: Vec<String> = bytes
                                .chunks_exact(4)
                                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                                .enumerate()
                                .filter(|(_, w)| *w != 0)
                                .map(|(i, w)| format!("{i}:{w:x}"))
                                .collect();
                            text += &format!(" [title's dwords not 0: {} of {}: {}]", set.len(), len / 4, set.iter().take(40).cloned().collect::<Vec<_>>().join(" "));
                        }
                        text
                    }
                    (RootType::Descriptor, Some(Root::View(address))) => {
                        let holders = crate::shadow::holders(*address, 1);
                        let list: Vec<String> = holders.iter().map(|(s, kind)| format!("#{} {kind} {:#x}+{:#x}", s.id(), s.span().0, s.span().1)).collect();
                        format!("root view at {address:#x}, held by [{}]", list.join(", "))
                    }
                    _ => continue,
                };
                said.push(format!("{} {:?} {at:?}: {text}", stage.shader.stage, u.kind));
            }
        }
        said.join("; ")
    }

    #[cfg(feature = "diagnostics")]
    fn chain_before(&self, list: &HostList, p: &HostPipeline) -> Option<crate::probe::cull::Probe> {
        use crate::probe::cull::{Bound, Role};
        let stage = p.stages.first()?;
        let role = stage.shader.chain?;
        let name = stage.shader.name().unwrap_or(&p.name);
        let t = stage.translated();
        let mut views: Vec<Bound> = Vec::new();
        for u in t.used.iter().filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Srv | ResourceType::Uav)) {
            let (unordered, at) = (u.kind == ResourceType::Uav, (u.slot, u.table_offset_dwords));
            if views.iter().any(|b| b.unordered == unordered && b.at == at) {
                continue;
            }
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(u.slot)) else {
                continue;
            };
            if let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                views.push(Bound { unordered, at, view });
            }
        }
        match role {
            Role::Cull => {
                let title_heap = self.heaps[0];
                let slot = |index: u32| -> Option<(u64, u64)> {
                    if title_heap == 0 {
                        return None;
                    }
                    let handle = crate::descriptor::heap(title_heap as This).handle(index)?;
                    crate::descriptor::host::buffer_range(&crate::descriptor::view(handle)?)
                };
                crate::probe::cull::before_cull(list, name, &views, &slot)
            }
            Role::Alloc | Role::Meshlets => crate::probe::cull::before_pass(name, &views),
        }
    }

    /// Diagnostics (`VICTORY_DISPATCH_VIEWS`): what the views a watched
    /// compute program reads and writes through tables show, at its 1st,
    /// 2nd, 3rd dispatch and then every 512th: each view's place, the title
    /// resource's kind, where its title memory is, whether the title fills
    /// it itself (then the host copy is as good as its last upload), and
    /// the state of its host copy.
    fn dispatch_views(&self, p: &HostPipeline, name: &str, groups: [u32; 3]) {
        static TIMES: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);
        let times = {
            let mut times = TIMES.lock().unwrap_or_else(|e| e.into_inner());
            let n = times.get_or_insert_with(std::collections::HashMap::new).entry(name.to_owned()).or_insert(0);
            *n += 1;
            *n
        };
        // (`VICTORY_DISPATCH_VIEWS_EVERY=<n>`: every nth in place of 512th.)
        static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let every = *EVERY.get_or_init(|| {
            std::env::var("VICTORY_DISPATCH_VIEWS_EVERY").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(512)
        });
        if times > 3 && !times.is_multiple_of(every) {
            return;
        }
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return;
        };
        let frame = crate::frame::current();
        later_said(frame);
        args_later(frame);
        // The object culls' heap and their list of batch headers.
        let (mut heap, mut headers) = (0u64, (0u64, 0u64));
        let mut lines = Vec::new();
        for u in t.used.iter().filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Srv | ResourceType::Uav)) {
            let at = (u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(u.slot)) else {
                lines.push(format!("{:?} {at:?}: no table", u.kind));
                continue;
            };
            let said = match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                Some(View::Shader(r, _) | View::Unordered(r, ..)) => {
                    let this = r as This;
                    match crate::resource::texture_kind(this) {
                        Some((width, height, format)) => format!(
                            "texture {width}x{height} format {format}, title fills it: {}, memory at {:#x}, host copy (state, bytes, address): {:?}",
                            crate::resource::title_fills(this),
                            crate::resource::texture_memory(this).map_or(0, |m| m.0 as usize),
                            crate::resource::copy_state(this),
                        ),
                        None => format!("buffer {:?}", crate::resource::buffer_bytes(this).map(|b| (b.0 as usize, b.1))),
                    }
                }
                Some(View::Placed(unordered, resource, desc)) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let mut said = format!("placed (unordered {unordered}): resource {resource:?}, view {:?}, at {address:#x}", &desc[..10]);
                    #[cfg(feature = "diagnostics")]
                    if resource[0] != 1 {
                        said += &placed_said(name, at, address, &resource, frame);
                    }
                    // A small buffer the program writes (its counters): the
                    // title's bytes now, and again some frames on
                    // ([`later_said`]): did what the card wrote come back?
                    let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                    if resource[0] == 1 && at == (0, 688) {
                        heap = address;
                    }
                    if resource[0] == 1 && at == (1, 0) {
                        headers = (address, width);
                    }
                    if resource[0] == 1 && (1..=64).contains(&width) {
                        let mut bytes = [0u8; 64];
                        let n = width as usize;
                        crate::host::copy_mapped(bytes.as_mut_ptr(), address as *const u8, n, false);
                        let words: Vec<u32> = bytes[..n].chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                        said += &format!(", title's dwords now {words:x?}");
                        if unordered {
                            let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
                            if later.len() < 256 {
                                later.push_back((name.to_owned(), at, address, n, frame, words));
                            }
                        }
                    }
                    said
                }
                Some(_) => "another kind of view".to_owned(),
                None => "nothing".to_owned(),
            };
            lines.push(format!("{:?} {at:?}: {said}", u.kind));
        }
        if heap != 0 && headers.0 != 0 && (name.contains("Prop_BatchCull") || name.contains("Tree_BatchCull")) {
            let title_heap = self.heaps[0];
            let slot = |index: u32| -> Option<(u64, u64)> {
                if title_heap == 0 {
                    return None;
                }
                let handle = crate::descriptor::heap(title_heap as This).handle(index)?;
                crate::descriptor::host::buffer_range(&crate::descriptor::view(handle)?)
            };
            lines.push(levels_said(heap, headers, &slot));
        }
        tracing::info!(frame, times, ?groups, "views of a watched dispatch (VICTORY_DISPATCH_VIEWS) {name}: {}", lines.join("; "));
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, LIGHT, RADIANCE, REFLECTIONS, Role, Views};
        if !crate::ambient::follows(role) {
            return false;
        }
        if role == Role::Miss {
            return self.ambient_miss(list, p);
        }
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        let entry = |kind: ResourceType, at: (u8, u32)| self.table_view(t, true, kind, at);
        let image = match role {
            Role::Resolve => entry(ResourceType::Uav, LIGHT),
            Role::Radiance => entry(ResourceType::Uav, RADIANCE),
            Role::Air => entry(ResourceType::Uav, AIR),
            Role::Reflect => REFLECTIONS.iter().find_map(|&at| {
                entry(ResourceType::Uav, at).filter(|(d, _)| {
                    d.Format.0 == 42 && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                })
            }),
            Role::Miss => return false,
        };
        let depth = match role {
            Role::Resolve => {
                #[cfg(feature = "diagnostics")]
                crate::ambient::note_depth_views(|(slot, offset)| match self.roots_ref(true).get(usize::from(slot)) {
                    Some(Root::Table(table)) => crate::descriptor::view(table + u64::from(offset) * 4),
                    _ => None,
                });
                entry(ResourceType::Srv, crate::ambient::depth_at())
            }
            Role::Radiance | Role::Air | Role::Reflect | Role::Miss => image,
        };
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = match role {
            Role::Resolve | Role::Reflect => 42,
            Role::Radiance | Role::Air | Role::Miss => 26,
        };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        if of.Format.0 != format || (seen.Width, seen.Height) != (of.Width, of.Height) || volume != (role == Role::Air) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            return false;
        }
        crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [of.Width as u32, of.Height],
        })
    }

    /// The stand-in for reflections after a dispatch of the miss program
    /// `p` (`crate::ambient`, `Role::Miss`, `VICTORY_AMBIENT_SPECULAR`;
    /// ported from VIctory-NVIDIA). Whether it recorded anything.
    fn ambient_miss(&self, list: &HostList, p: &HostPipeline) -> bool {
        use crate::ambient::{MISS_DEPTH, MISS_LIGHT, MissNote, Role, Views};
        let role = Role::Miss;
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it).
        let layer = t
            .used
            .iter()
            .find(|u| u.root == RootType::Constants)
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX);
        // The alpha layer only with VICTORY_AMBIENT_SPECULAR_ALPHA=1: its pixels
        // are of transparent surfaces (glass, foam, wakes on water) and the
        // depth read is the opaque one behind them; outdoors on water that is
        // the bottom, the reflected direction is wrong and the estimate dark
        // (VIctory-NVIDIA play session 2026-11-27: dark patches on the water
        // around a boat).
        let alpha_too = std::env::var("VICTORY_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "1");
        if !(layer == crate::ambient::MISS_OPAQUE || (alpha_too && layer == crate::ambient::MISS_ALPHA)) {
            crate::ambient::note_miss(MissNote::Water);
            return false;
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names (the
            // miss program's depth and most of its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match view {
                View::Shader(r, _) | View::Unordered(r, ..) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first: where the
        // usual place has none, the first table entry of that kind that fits
        // (a 2D R11G11B10 image; a 2D 32-bit depth twice its size each way).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors).
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth32 = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = entry(ResourceType::Uav, MISS_LIGHT).or_else(|| {
            scan(ResourceType::Uav, &|d| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26)
        });
        // The picture's depth: twice the rays' image each way.
        let twice = |d: &D3D12_RESOURCE_DESC| {
            image.as_ref().is_some_and(|(i, _)| {
                d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
            })
        };
        let usual = if stencil_at(MISS_DEPTH) {
            static STENCIL: AtomicU64 = AtomicU64::new(0);
            if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::info!(?role, at = ?MISS_DEPTH, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
            }
            None
        } else {
            entry(ResourceType::Srv, MISS_DEPTH)
        };
        let depth = usual.filter(|(d, _)| twice(d)).or_else(|| scan(ResourceType::Srv, &|d| depth32(d) && twice(d)));
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            crate::ambient::note_miss(MissNote::NotReady);
            // Once per program: what its tables hold, so one run names the
            // place of the rays' image and of the depth.
            static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() < 16 && !seen.contains(&p.name) {
                seen.push(p.name.clone());
                let held: Vec<String> = t
                    .used
                    .iter()
                    .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                    .map(|u| {
                        let at = (u.slot, u.table_offset_dwords);
                        match entry(u.kind, at) {
                            Some((d, _)) => format!(
                                "{:?}{:?} {}x{} f{} dim{}{}",
                                u.kind,
                                at,
                                d.Width,
                                d.Height,
                                d.Format.0,
                                d.Dimension.0,
                                if stencil_at(at) { " stencil" } else { "" }
                            ),
                            None => format!("{:?}{:?} -", u.kind, at),
                        }
                    })
                    .collect();
                tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
            }
            return false;
        };
        // The miss program's image (R11G11B10_FLOAT) is of half the
        // picture's size, its depth (32-bit) of the whole.
        let sizes = {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            matches!(
                seen.Format,
                DXGI_FORMAT_R32_TYPELESS
                    | DXGI_FORMAT_R32_FLOAT
                    | DXGI_FORMAT_D32_FLOAT
                    | DXGI_FORMAT_R32G8X24_TYPELESS
                    | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            ) && seen.Width >= of.Width
                && seen.Height >= of.Height
                && seen.Width <= of.Width * 4
        };
        if of.Format.0 != 26 || !sizes || of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            crate::ambient::note_miss(MissNote::NotReady);
            return false;
        }
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        });
        if ran {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
    }

    /// The view a shader of the bound pipeline reads through a table, at
    /// (root parameter, dwords into the table): its texture's or buffer's
    /// description and its place in the bound view heap. Tables made afresh
    /// for the draw are found where they were made (`ambient_tables`).
    fn table_view(
        &self,
        t: &crate::pipeline::Translated,
        compute: bool,
        kind: ResourceType,
        (slot, offset): (u8, u32),
    ) -> Option<(D3D12_RESOURCE_DESC, D3D12_GPU_DESCRIPTOR_HANDLE)> {
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()?;
        t.used.iter().find(|u| {
            u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
        })?;
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        let resource = match crate::descriptor::view(table + u64::from(offset) * 4)? {
            View::Shader(r, _) | View::Unordered(r, ..) => r,
            _ => return None,
        };
        let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
            Some(m) => m.1,
            None => self.user_value(compute, slot, RootType::Table, 0),
        };
        let host = crate::resource::host_resource(resource as This)?;
        // SAFETY: a live resource.
        let desc = unsafe { host.GetDesc() };
        Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
    }

    /// The place in the bound view heap of the view a shader of the bound
    /// pipeline reads through a table at (root parameter, dwords into the
    /// table), whatever it views (buffers too).
    fn table_handle(
        &self,
        t: &crate::pipeline::Translated,
        compute: bool,
        kind: ResourceType,
        (slot, offset): (u8, u32),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()?;
        t.used.iter().find(|u| {
            u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
        })?;
        let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
            Some(m) => m.1,
            None => self.user_value(compute, slot, RootType::Table, 0),
        };
        Some(heap.gpu_handle((start + offset * 4) / 32))
    }

    /// The light probe after a draw or dispatch (`crate::lightprobe`).
    fn light_probe(&mut self, list: &HostList, p: &HostPipeline, compute: bool) {
        use crate::lightprobe::{AVERAGE, BEFORE, LUX_IN, LUX_OUT, Role};
        let Some(stage) = p.stages.iter().find(|s| s.shader.probe.is_some()) else {
            return;
        };
        let t = stage.translated();
        let done = match (stage.shader.probe, compute) {
            (Some(Role::Exposure), false) => match (
                self.table_handle(t, false, ResourceType::Srv, AVERAGE),
                self.table_handle(t, false, ResourceType::Srv, BEFORE),
            ) {
                (Some(a), Some(b)) => crate::lightprobe::after_exposure(list, a, b),
                _ => {
                    once!("light probe: the exposure program's inputs are not where they were");
                    false
                }
            },
            (Some(Role::Lux), true) => match (
                self.table_handle(t, true, ResourceType::Srv, LUX_IN),
                self.table_handle(t, true, ResourceType::Uav, LUX_OUT),
            ) {
                (Some(a), Some(b)) => crate::lightprobe::after_lux(list, a, b),
                _ => {
                    once!("light probe: the lux program's views are not where they were");
                    false
                }
            },
            _ => false,
        };
        if done {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// For the frame listing, after a draw whose shader `VICTORY_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (`PS_DeferredPedTexturedNC`, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    if (crate::host::dred_on() || crate::host::dred_light())
                        && let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This)
                    {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, "a mesh dispatch of more groups than the host takes: cut");
                    }
                    // SAFETY: an open list with everything set.
                    unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) };
                    self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// `written`: whether the shader can write through the entry
    /// ([`TableGroup::written`]).
    /// The census of tables made afresh ([`table_census`]): this one, of
    /// `n` slots at `table`, whose key among the list's tables is `key`.
    /// `unpicked`: its shader picks none of its slots by index.
    fn table_counted(&mut self, table: u64, n: u32, group: &TableGroup, key: &(u64, u32, u64), unpicked: bool) {
        let mut shape = RecordHash::default();
        let mut constants = 0u64;
        for k in 0..n {
            // SAFETY: a descriptor slot in title memory.
            let words = unsafe { ((table + u64::from(k) * 32) as *const [u32; 3]).read_unaligned() };
            if crate::descriptor::is_constant_record(words) {
                constants += 1;
                shape.add([2, 0, 0]);
            } else {
                shape.add(words);
            }
        }
        for &k in &group.halves {
            shape.add([1, k, 0]);
        }
        let found = self.fresh_tables.contains_key(key);
        // (Told apart by a first seeing only for tables that are new: one
        // found again was counted when it was made.)
        let seen = !found && !self.table_shapes.insert((n, shape.0));
        let kind = table_kind(found, seen, unpicked && !group.has_uav);
        TABLE_CENSUS[0].fetch_add(1, Ordering::Relaxed);
        TABLE_CENSUS[kind].fetch_add(1, Ordering::Relaxed);
        if !found {
            TABLE_CENSUS[5].fetch_add(u64::from(n), Ordering::Relaxed);
            TABLE_CENSUS[6].fetch_add(constants, Ordering::Relaxed);
        }
    }

    /// [`readable`] for the shader-resource view of record `words`, unless
    /// this list's draws did it already and nothing it goes by has changed
    /// since (`VICTORY_DRAW_CACHES`): then only what it left for the draw
    /// is set again (the tested depth read, [`ZERO_READ`]). `view` is asked
    /// for only when the work is to be done; `None`: no view there.
    fn srv_readable(&mut self, list: &HostList, words: [u32; 3], view: impl FnOnce() -> Option<View>) -> Option<SrvDid> {
        let tested = TESTED_DEPTH.get();
        let key = SrvKey { words, tested: tested.0, epoch: list.write_epoch(), retired: crate::descriptor::retired() };
        if let Some(did) = self.srv_caches.as_ref().and_then(|c| c.ready(key)) {
            SRV_CACHED[1].fetch_add(1, Ordering::Relaxed);
            did.again();
            return Some(did);
        }
        let view = view()?;
        TESTED_DEPTH.set((tested.0, false));
        readable(list, ResourceType::Srv, &view, false);
        let did = SrvDid { depth: TESTED_DEPTH.get().1, zero: crate::descriptor::host::zero_placed(&view) };
        TESTED_DEPTH.set(tested);
        did.again();
        SRV_CACHED[2].fetch_add(1, Ordering::Relaxed);
        // (The epoch as it is now: what this changed itself it need not do again.)
        let key = SrvKey { epoch: list.write_epoch(), ..key };
        self.srv_caches.get_or_insert_with(SrvCaches::new).note_ready(key, did);
        Some(did)
    }

    fn table_entry(&mut self, list: &HostList, u: &UsedResource, written: bool, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        // A record this list's draws handled at this slot, in this frame,
        // with nothing changed that it goes by: the slot's descriptor is
        // made from it still, what it shows is up to date, and the slot is
        // marked a table's (`VICTORY_DRAW_CACHES`; a shader resource's
        // readiness does not go by `written`, nor by whether the shader
        // stores).
        if u.kind == ResourceType::Srv
            && crate::host::draw_caches()
            && let Some(words) = crate::descriptor::record_at(handle)
        {
            let frame = crate::frame::current();
            let key = SrvKey { words, tested: TESTED_DEPTH.get().0, epoch: list.write_epoch(), retired: crate::descriptor::retired() };
            if let Some(did) = self.srv_caches.as_ref().and_then(|c| c.direct(handle, frame, key))
                && host.is_quick_made(index, words)
            {
                SRV_CACHED[0].fetch_add(1, Ordering::Relaxed);
                did.again();
                return;
            }
            let Some(view) = host.mirror(index, handle, true) else {
                return;
            };
            let texture = crate::descriptor::host::is_texture_view(&view);
            let Some(did) = self.srv_readable(list, words, || Some(view)) else {
                return;
            };
            // Up to date by this draw: not the texture pass's to make.
            if texture {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
            let key = SrvKey { epoch: list.write_epoch(), ..key };
            self.srv_caches.get_or_insert_with(SrvCaches::new).note_direct(handle, frame, key, did);
            return;
        }
        // A table that does not begin on a descriptor: the shader's heap
        // index ((the table's offset + the place) / 32, `user_value`) of a
        // place in the entry's descriptor need not be the entry's, so what
        // it names is not known here.
        let written = written || table.checked_sub(heap.start).is_none_or(|at| at % 32 != 0);
        if let Some(view) = host.mirror(index, handle, true) {
            readable(list, u.kind, &view, written);
            if crate::descriptor::host::zero_placed(&view) {
                ZERO_READ.set(true);
            }
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
        }
    }

    /// Whether a table holding constant buffers can keep the title's own
    /// slots, as tables without them do (`VICTORY_CBV_DIRECT=1`, [`cbv_direct`];
    /// ReVIctory 8fa87b7): the shader picks none of its slots by index, and
    /// every constant buffer it names is in title memory in place (renderer
    /// port 1), on 256 bytes, with the host's view of it inside its memory,
    /// in a slot of the host's range that does not show an older copy. Then
    /// the constant buffer view `table_entry`'s mirror makes in the title's
    /// slot is the host's own (`descriptor::host` `make_twinned`), read where
    /// the title wrote it when the list runs instead of copied at submission
    /// (the title's constant ring is written once per allocation, and a page
    /// is used again only after the card is past it: the title waits for
    /// one, `victory_loader::constant_ring`). With the
    /// title's constant buffers put on 256 bytes (the loader's
    /// `VICTORY_TITLE_CBV_ALIGN=256`) most tables with constant buffers
    /// qualify; without, only those on 256 by chance. Otherwise: made afresh
    /// as before, and why.
    fn constants_direct(&self, group: &TableGroup, compute: bool) -> Result<(), Afresh> {
        if !group.indexed.is_empty() {
            return Err(Afresh::Indexed);
        }
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(group.slot)) else {
            return Err(Afresh::Heap);
        };
        let Some(heap) = self.heap_of(table).filter(|h| !h.samplers()) else {
            return Err(Afresh::Heap);
        };
        let Some(host) = heap.host() else {
            return Err(Afresh::Heap);
        };
        for u in group.entries.iter().filter(|u| u.kind == ResourceType::Cbv) {
            let handle = table + u64::from(u.table_offset_dwords) * 4;
            let Some(index) = heap.index(handle).filter(|&i| i < host.count()) else {
                return Err(Afresh::Heap);
            };
            let Some(View::Constant(address, size)) =
                crate::descriptor::view(handle).filter(|v| matches!(v, View::Constant(_, size) if *size > 0))
            else {
                return Err(Afresh::Other);
            };
            let Some(shadow) = crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) else {
                return Err(Afresh::NotInPlace);
            };
            if !shadow.gpu(address).is_multiple_of(256) {
                return Err(Afresh::Unaligned);
            }
            // (The view is of whole 256s: none past the memory it is in.)
            if !direct_fits(shadow.left(address), size) {
                return Err(Afresh::Other);
            }
            if !host.shows_or_unmade(index, handle, &shadow.buffer) {
                return Err(Afresh::Stale);
            }
        }
        Ok(())
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    ///
    /// A table with a view its shader is shown as the unsigned twin is made
    /// afresh too ([`TablePlan::with_halves`]).
    ///
    /// With `VICTORY_CBV_DIRECT=1` ([`cbv_direct`]) a table holding constant
    /// buffers that are all in title memory in place and on 256 bytes keeps
    /// the title's slots instead ([`State::constants_direct`]).
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        let mut fresh = [0u64; 4];
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        // (Port 5 reads constant buffers as raw bytes, through twins this
        // does not make.)
        let direct_on = cbv_direct() && !crate::port_cbv::on();
        for group in &plan.groups {
            let slot = group.slot;
            // Made afresh whatever its constant buffers: views shown in other
            // formats, or slots past the host's heap.
            let other = || match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::Table(table)) => {
                    halves_shown(group, table)
                        || self.heap_of(table).is_some_and(|heap| {
                            heap.host().is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                        })
                }
                _ => false,
            };
            let needs_snapshot = if group.has_cbv && direct_on {
                let why = match self.constants_direct(group, compute) {
                    Ok(()) if other() => Some(Afresh::Other),
                    Ok(()) => None,
                    Err(why) => Some(why),
                };
                direct_count(why);
                why.is_some()
            } else {
                group.has_cbv || other()
            };
            if needs_snapshot {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            }
        }
        for &(g, e) in &plan.direct {
            let group = &plan.groups[g];
            if !selected_slot(&fresh, group.slot) {
                self.table_entry(list, &group.entries[e], group.written[e], compute);
            }
        }
        let mut made = Few::default();
        for group in &plan.groups {
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let entries = &group.entries;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(
                        compute,
                        index.constant_slot,
                        RootType::Constants,
                        index.constant_dword,
                    );
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            // The descriptors the shader moves halves through are made too,
            // and the table reaches them: they may lie past the range starts
            // the entries give (a range of several views names only its first).
            selected.extend(&group.halves);
            selected.sort_unstable();
            selected.dedup();
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                continue;
            }
            // The table and what its entries hold (record words).
            let key = {
                let mut h = RecordHash::default();
                for k in 0..n {
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
                }
                // (Another table than the same slots made for a shader that
                // reads them in the title's formats.)
                for &k in &group.halves {
                    h.add([1, k, 0]);
                }
                (table, n, h.0)
            };
            if table_census() {
                self.table_counted(table, n, group, &key, selected.is_empty());
            }
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = (std::ptr::from_ref(plan) as usize, plan.direct.len(), STORES.get(), TESTED_DEPTH.get().0);
            let part = self.part;
            if let Some(known) = self
                .fresh_tables
                .get_mut(&key)
                .filter(|known| found_again(known.part, part, made_before_a_cut))
            {
                let first = known.first;
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && known.epoch == list.write_epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                let caches = crate::host::draw_caches();
                for (u, &written) in entries.iter().zip(&group.written).filter(|(u, _)| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    // (A shader resource this list brought up to date
                    // already, wherever its record lies: `VICTORY_DRAW_CACHES`.)
                    if caches
                        && u.kind == ResourceType::Srv
                        && let Some(words) = crate::descriptor::record_at(handle)
                    {
                        self.srv_readable(list, words, || crate::descriptor::view(handle));
                        continue;
                    }
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view, written);
                        if crate::descriptor::host::zero_placed(&view) {
                            ZERO_READ.set(true);
                        }
                    }
                }
                for k in selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view, group.indexed_written);
                        if crate::descriptor::host::zero_placed(&view) {
                            ZERO_READ.set(true);
                        }
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.write_epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        known.ready.push((reader, depth));
                    }
                }
                made.push((slot, first * 32));
                continue;
            }
            let Some(first) = self.take_dynamic(std::ptr::from_ref(heap) as usize, host, n) else {
                // No room: the draw must not run with the title's own
                // offsets (slots never made for it); `bind` drops it.
                made.push((slot, u32::MAX));
                continue;
            };
            self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new(), part });
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // The list holds what this table's views show, and nulls its
            // slots before it gives them back (`VICTORY_LIST_HOLDS`).
            let holds = list_views && crate::descriptor::host::list_holds();
            if holds {
                self.nulled.push((std::ptr::from_ref(heap) as usize, host.id(), first, n));
            }
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            for k in 0..n {
                let index = first + k;
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                // (Not at a half place: its twin is not the view kept.)
                if list_views
                    && group.halves.binary_search(&k).is_err()
                    && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                    && let Some(mut listed) = host.make_listed(recording, words, index, holds.then_some(&mut self.held))
                {
                    let kind = group
                        .entry(k)
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.write_epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) = crate::descriptor::host::listed_view(recording, words) {
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view, group.written_at(k));
                            if crate::descriptor::host::zero_placed(&view) {
                                ZERO_READ.set(true);
                            }
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv {
                                listed.ready = (list.write_epoch(), tested.0, depth);
                            }
                        }
                    }
                    if let Some(title) = title_first
                        && listed.texture
                        && listed.tabled != Some((title + k, kind.is_some()))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    continue;
                }
                let used = group.entry(k);
                match crate::descriptor::view(table + u64::from(k) * 32) {
                    Some(View::Constant(address, size)) => {
                        // Renderer port 5: title memory in place is the
                        // card's to read where it is; nothing is copied.
                        if crate::port_cbv::in_place_on() {
                            match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
                                Some(shadow) => {
                                    if host.constant_raw_at(index, &shadow.buffer, shadow.gpu(address), size) {
                                        crate::port_cbv::in_place(size);
                                        continue;
                                    }
                                    crate::port_cbv::copied(false);
                                }
                                None => crate::port_cbv::copied(true),
                            }
                        }
                        let Some((buffer, gpu, to)) = list.scratch_held(u64::from(size)) else {
                            host.make_null(index);
                            continue;
                        };
                        direct_note_copy(address, size);
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        list.defer_constants(to, address as *const u8, size as usize, slot);
                        host.constant_at(index, &buffer, gpu, size);
                    }
                    Some(view) => {
                        match group.half_shown(k, &view) {
                            Some(shown) => host.make_at(index, &shown),
                            None => host.make_at(index, &view),
                        }
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        if let Some(kind) = kind {
                            readable(list, kind, &view, group.written_at(k));
                            if crate::descriptor::host::zero_placed(&view) {
                                ZERO_READ.set(true);
                            }
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, "a table entry without a view");
                        }
                    }
                }
            }
            made.push((slot, first * 32));
        }
        made
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// Frame generation: at a full-screen draw that lays the UI layer over
    /// the frame ([`crate::pipeline::host::HostPipeline::over`]), the target
    /// as it is before it ([`crate::framegen::keep_before_ui`]).
    fn keep_frame_before_ui(&self, list: &HostList) {
        const COPY_SOURCE: u32 = 0x800;
        if !crate::framegen::enabled() || self.targets.len() != 1 {
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        if !p.over {
            return;
        }
        let target = self.targets[0] as This;
        let (Some(host), Some(texture)) = (crate::host::host(), crate::resource::host_resource(target).cloned()) else {
            return;
        };
        crate::list::ensure_state(list, target, COPY_SOURCE);
        crate::framegen::keep_before_ui(&host.device, list, &texture);
    }

    /// Frame generation: the UI layer that draw lays over the frame goes to
    /// the proxy swap chain instead ([`crate::framegen::keep_ui_layer`]);
    /// true if the draw is to be left out.
    fn ui_layer_to_proxy(&self, list: &HostList) -> bool {
        const SHADER_READ: u32 = 0x40 | 0x80;
        if !crate::framegen::enabled() || self.targets.len() != 1 {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return false };
        if !p.over {
            return false;
        }
        let Some(target) = crate::resource::host_resource(self.targets[0] as This) else { return false };
        // SAFETY: a live resource.
        let size = unsafe { target.GetDesc() };
        let size = [size.Width as u32, size.Height];
        // The layer: the texture of the target's size its pixel stage reads.
        let mut layer = None;
        for stage in p.stages.iter().filter(|s| s.shader.stage == "pixel") {
            for u in &stage.translated().used {
                let (RootType::Table, Some(Root::Table(table))) = (u.root, self.roots_ref(false).get(usize::from(u.slot))) else {
                    continue;
                };
                let handle = table + u64::from(u.table_offset_dwords) * 4;
                if let Some(View::Shader(r, _)) = crate::descriptor::view(handle)
                    && let Some(t) = crate::resource::host_resource(r as This)
                {
                    // SAFETY: a live resource.
                    let d = unsafe { t.GetDesc() };
                    if [d.Width as u32, d.Height] == size {
                        layer = Some((r as This, t.clone()));
                    }
                }
            }
        }
        let (Some((resource, texture)), Some(host)) = (layer, crate::host::host()) else { return false };
        crate::list::ensure_state(list, resource, SHADER_READ);
        crate::framegen::keep_ui_layer(&host.device, list, &texture, size)
    }

    /// Frame generation 4 (`VICTORY_FIDELITYFX_FRAMEGEN=4`): the camera of
    /// the title's full-screen velocity pass ([`crate::framegen::camera`]).
    fn record_framegen_camera(&self, list: &HostList) {
        if !crate::framegen::ml_enabled() {
            return;
        }
        let Some(pipeline) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        // The confirmed 1.0.2.1 velocity pass, identified by both shaders.
        if !pipeline.stages.iter().any(|s| s.shader.hash == "4adcfeaa24ae6450")
            || !pipeline.stages.iter().any(|s| s.shader.hash == "9ab96b7a002d6ac8")
        {
            return;
        }
        let Some(Root::Table(table)) = self.roots_ref(false).get(1) else { return };
        let Some(handle) = table.checked_add(8 * 4) else { return };
        let Some(View::Constant(address, size)) = crate::descriptor::view(handle) else { return };
        let Some(viewport) = self.viewports.first() else { return };
        crate::framegen::camera::record(list, address, size, [viewport.Width, viewport.Height]);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if vertices == 3 && instances == 1 {
            self.keep_frame_before_ui(list);
            if self.ui_layer_to_proxy(list) {
                return;
            }
        }
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            if count == 3 && instances == 1 {
                self.record_framegen_camera(list);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from, n * 3 * stride, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; n * 3 * stride];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            self.drew(list, crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self) {
        match &mut self.batch {
            Some(batch) if batches() == 2 => batch.wrote = true,
            _ => self.end_batch(END_WRITTEN),
        }
    }

    /// Ends the open clamp batch, if any, counted by why ([`BATCH_ENDS`]).
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    fn end_batch(&mut self, why: usize) {
        if self.batch.take().is_some() {
            #[cfg(feature = "diagnostics")]
            BATCH_ENDS[why].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A draw with the pipeline `p` was recorded (as [`State::buffers_written`]
    /// if its shaders can store to buffers).
    fn drew(&mut self, list: &HostList, p: Option<&HostPipeline>) {
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.end_batch(END_STORING_DRAW);
        }
        if let Some(p) = p
            && p.stages.iter().any(|s| s.shader.probe.is_some())
        {
            self.light_probe(list, p, false);
        }
    }

    /// A buffer was copied to: what was clamped of it ahead is clamped anew.
    pub(crate) fn copied(&mut self) {
        self.window = None;
        self.end_batch(END_COPY);
    }

    /// The title waits for earlier work (a barrier or a pipeline sync).
    pub(crate) fn synced(&mut self) {
        self.end_if_written(END_SYNCED);
    }

    /// [`State::synced`], counted as `why`: a draw after dispatches waits
    /// for them as the title's wait does.
    fn end_if_written(&mut self, why: usize) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.end_batch(why);
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]). `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(ID3D12Resource, u64)> {
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.end_batch(END_LIST);
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.end_if_written(END_DRAW_AFTER_DISPATCHES);
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            indirect_path(0);
            return Some((b.scratch.clone(), at));
        }
        // The open batch cannot take it: its source is not one of the
        // batch's, or its table is full.
        let why = match &self.batch {
            Some(b) if !b.table.knows(id) => END_SOURCE,
            _ => END_FULL,
        };
        self.end_batch(why);
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args))?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false });
        indirect_path(1);
        Some((scratch, at))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        // Renderer port 1: arguments (or their count) in the title's memory
        // read in place ([`in_place_order`]): clamped alone, right before
        // their execution, after a wait for every earlier shader write.
        let in_place = args.in_place() || counter.as_ref().is_some_and(|(s, _)| s.in_place());
        if in_place {
            in_place_indirect(arguments, kind);
        }
        let ordered = in_place && in_place_order();
        // Alone (`VICTORY_PORT_CONSTANTS_ORDER_ALONE=1`): no batch at all.
        // Else a batch that a shader writing buffers was recorded after is
        // not used: a new one is opened here, after it (what
        // `VICTORY_INDIRECT_BATCH=1` does for every batch).
        let alone = ordered && in_place_alone();
        if ordered {
            if alone || self.batch.as_ref().is_some_and(|b| b.wrote) {
                self.end_batch(END_IN_PLACE);
            }
            self.window = None;
        }
        // One record without a count: clamped in a batch (`batches`).
        let batch = if !alone && batches() > 0 && max == 1 && count.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, &args, arguments, kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && !ordered
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        #[cfg(feature = "diagnostics")]
        let batched = batch.is_some();
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base));
        if batch.is_none() && hit.is_some() {
            indirect_path(2);
        }
        let (bounded, at) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0.
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                let bounded = if windowed && records > 1 {
                    indirect_path(3);
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records))
                } else {
                    indirect_path(4);
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records))
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0)
            }
        };
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => self.bind(list, p, true),
            _ => false,
        };
        if !ran {
            why("prepare failed");
            return false;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == MESH {
            self.mesh_scissor(list, true);
        }
        #[cfg(feature = "diagnostics")]
        let chain = if kind == DISPATCH { self.chain_before(list, p) } else { None };
        // Diagnostics (`VICTORY_CULL_PROBE`): a mesh draw of a level's
        // instance list of the probed frame's cull is counted: what its mesh
        // program put out, what was drawn after clipping, the pixel
        // program's invocations and the samples that passed.
        #[cfg(feature = "diagnostics")]
        let counted_draw = if kind == MESH && crate::probe::cull::counting() {
            let mut views = Vec::new();
            for stage in p.stages.iter().filter(|s| s.shader.stage == "mesh") {
                let t = stage.translated();
                for u in t.used.iter().filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table) {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                        continue;
                    };
                    if let Some((copy, address, len)) = crate::descriptor::host::buffer_copy(&view) {
                        views.push(((u.slot, u.table_offset_dwords), copy, address, len));
                    }
                }
            }
            let at: Vec<u64> = views.iter().map(|v| v.2).collect();
            crate::probe::cull::count_begin(list, &at).map(|(c, which)| {
                let other = |at: (u8, u32)| views.iter().find(|v| v.0 == at).map(|v| (v.2, v.3));
                let (matrices, constants) = (other((1, 24)), other((1, 40)));
                // The allocation word of the draw's meshlet list (in the heap,
                // at four times the low 27 bits of the first root constant),
                // and the list itself: the buffer in the slot of the title's
                // descriptor heap that Srv (0, 400) names at byte 0x7f8.
                let dw0 = self.roots_ref(false).iter().find_map(|r| match r {
                    Root::Constants(c) => c.first().copied(),
                    _ => None,
                });
                let mut more = Vec::new();
                if let (Some(dw0), Some(heap)) = (dw0, views.iter().find(|v| v.0 == (0, 688))) {
                    let at = heap.2 + 4 * u64::from(dw0 & 0x7ff_ffff);
                    if at + 4 <= heap.2 + heap.3 {
                        more.push(("allocation word".to_owned(), heap.1.clone(), at, 4));
                    }
                }
                // The vertices and indices: the mesh program's root views, their
                // first 2 KiB on the card against the title's.
                for stage in p.stages.iter().filter(|s| s.shader.stage == "mesh") {
                    let t = stage.translated();
                    for u in t.used.iter().filter(|u| u.root == RootType::Descriptor) {
                        if let Some(Root::View(address)) = self.roots_ref(false).get(usize::from(u.slot)) {
                            if let Some((copy, _)) = crate::shadow::holders(*address, 1).into_iter().next() {
                                let len = copy.left(*address).min(2048);
                                more.push((format!("compared root view {}", u.slot), copy, *address, len));
                            }
                        }
                    }
                }
                let mut picked = String::new();
                if let Some(names) = views.iter().find(|v| v.0 == (0, 400) && v.3 >= 0x7fc) {
                    let mut slot = [0u8; 4];
                    crate::host::copy_mapped(slot.as_mut_ptr(), (names.2 + 0x7f8) as *const u8, 4, false);
                    let slot = u32::from_le_bytes(slot);
                    let found = (self.heaps[0] != 0)
                        .then(|| crate::descriptor::heap(self.heaps[0] as This).handle(slot))
                        .flatten()
                        .and_then(crate::descriptor::view)
                        .and_then(|view| crate::descriptor::host::buffer_copy(&view));
                    picked = match found {
                        Some((copy, address, len)) => format!("; the meshlet list by heap slot {slot}: {address:#x}+{len:#x} in {}", crate::probe::said(&copy, address, len)),
                        None => format!("; the meshlet list by heap slot {slot}: no buffer"),
                    };
                }
                (c, views.swap_remove(which), matrices, constants, more, picked)
            })
        } else {
            None
        };
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        #[cfg(feature = "diagnostics")]
        let stamp = if kind == DISPATCH { crate::host::rtstamps::before(&list.list) } else { None };
        unsafe {
            list.list.ExecuteIndirect(
                &signature,
                max,
                &bounded,
                at,
                counter.as_ref().map(|(s, _)| &s.buffer),
                counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
            )
        };
        #[cfg(feature = "diagnostics")]
        if let Some(chain) = chain {
            crate::probe::cull::after(list, chain);
        }
        #[cfg(feature = "diagnostics")]
        if let Some((counting, (at, copy, address, len), matrices, view_constants, more, picked)) = counted_draw {
            if let Some((address, len)) = view_constants {
                crate::probe::cull::view_constants(address, len);
            }
            let names: Vec<&str> = p.stages.iter().filter_map(|s| s.shader.name()).collect();
            let constants: Vec<String> = self
                .roots_ref(false)
                .iter()
                .enumerate()
                .filter_map(|(i, r)| match r {
                    Root::Constants(c) => Some(format!("{i}: {:x?}", &c[..c.len().min(4)])),
                    _ => None,
                })
                .collect();
            let hashes: Vec<String> = p.stages.iter().map(|s| format!("{} {}", s.shader.stage, s.shader.hash)).collect();
            let programs = format!("{} [{}]", names.join(" + "), hashes.join(", "));
            let said = format!("{}; the list at mesh Srv {at:?}+{len:#x}; root constants {}; arguments at {arguments:#x}; view constants at {:#x}{picked}", programs, constants.join(" "), view_constants.map_or(0, |v| v.0));
            crate::probe::cull::count_end(list, counting, said, Some((copy, address, len)), matrices, more);
        }
        if kind == MESH {
            self.mesh_scissor(list, false);
        }
        #[cfg(feature = "diagnostics")]
        if stamp.is_some() {
            crate::host::rtstamps::after(&list.list, stamp, self.stamp_kind(p), p.pso.as_raw() as usize, &p.name);
        }
        // Diagnostics (`VICTORY_CULL_PROBE`): the arguments a mesh draw ran,
        // in its host copy and clamped. The scratch is readable as arguments
        // here: a batch's is left so by its clamp (`indirect/batch.rs`), and
        // the list's own is as the list tracks it.
        #[cfg(feature = "diagnostics")]
        if kind == MESH && crate::probe::cull::on() && crate::probe::cull::draw_wanted(arguments) {
            let readable = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
            let scratch = (batched || list.indirect_state(&bounded) == readable).then_some((&bounded, at, readable));
            let names: Vec<&str> = p.stages.iter().filter_map(|s| s.shader.name()).collect();
            let counted = counter.as_ref().map(|(s, at)| (s, *at));
            crate::probe::cull::draw(list, &names.join(" + "), &args, arguments, (stride, max), counted, scratch);
            // Which host copy each buffer view of the draw's programs reads
            // (the first three draws of each pair of programs): the meshlet
            // list the cull's last pass writes lies in two host copies (a
            // buffer's and a window's, run cull-probe), and a draw that
            // reads the other one reads what title memory held.
            static SAID: std::sync::Mutex<Option<std::collections::HashMap<String, u32>>> = std::sync::Mutex::new(None);
            let key = names.join(" + ");
            let n = {
                let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                let n = said.get_or_insert_with(Default::default).entry(key.clone()).or_insert(0);
                *n += 1;
                *n
            };
            // (And every draw of a probed instance, with what it is: the
            // pixel program's per-draw record, Srv (1, 0), holds at +0x20
            // the dword that turns its fade threshold round.)
            let wanted = crate::probe::cull::wanted_draw(arguments);
            if let Some(what) = &wanted {
                // The card's bytes of the mesh program's small views in the
                // heap, at the draw.
                let mut small = Vec::new();
                for stage in p.stages.iter().filter(|s| s.shader.stage == "mesh") {
                    let t = stage.translated();
                    // (The draw's own table, root parameter 1: the views of the
                    // frame's table, parameter 0, are many and not what differs.)
                    for u in t.used.iter().filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table && u.slot == 1) {
                        let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                            continue;
                        };
                        let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                            continue;
                        };
                        if let Some((copy, address, len)) = crate::descriptor::host::buffer_copy(&view)
                            && len <= 0x800
                            && small.len() < 8
                        {
                            small.push((format!("mesh Srv {:?}+{len:#x}", (u.slot, u.table_offset_dwords)), copy, address, len));
                        }
                    }
                }
                crate::probe::cull::draw_small(list, &format!("{what}; {key}"), small);
                tracing::info!("cull probe: mesh draw views OF A PROBED INSTANCE ({what}) {key}: {}", self.draw_views(p));
            } else if n <= 12 {
                tracing::info!("cull probe: mesh draw views {key}: {}", self.draw_views(p));
            }
        }
        if kind == DISPATCH {
            self.buffers_written();
            if let Some(name) = p.stages.first().and_then(|s| s.shader.watched.as_deref()) {
                self.dispatch_views(p, name, [max, 0, 0]);
            }
            // The stand-in for reflections after `CS_RayMiss` (`Role::Miss`) or
            // `CS_TemporalResolve2_Opaque` / `CS_TemporalResolve1_Alpha`
            // (`Role::Reflect`): both are dispatched indirectly.
            if let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Reflect)) =
                p.stages.first().and_then(|s| s.shader.ambient)
                && crate::ambient::on()
                && self.ambient(list, p, role)
            {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
        } else {
            self.drew(list, Some(p));
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

/// For [`State::dispatch_views`], of a prop or tree cull: what the title's
/// own bytes say each instance of its batches should be drawn as, worked
/// out here as the program does it (read from its console code,
/// 2026-11-26): the batch header at heap offset `hdr` (one per group of 64,
/// from the list `headers`), its view block `P = H[hdr]`, its archetype
/// `A = H[hdr + 8]`, the instances (64 bytes each, their place in the w of
/// a 3x4 matrix) at `H[hdr + 44] + 64 i` of the heap, or of the buffer in
/// the descriptor heap's slot `H[hdr + 40]` where that is not 0 (`slot`
/// gives that buffer's title memory), the distance to `P[0x108]`, the
/// levels' distances `A[0x48..0x54]` (negative: no such level; past them
/// all: the last there is), the fade `A[0x58]`, `A[0x5c]` (past its end
/// the instance is not drawn), and the level's output
/// `B = H[hdr + 12 + 4 L]`, written to only if it is not -1.
///
/// Counted for instances in the heap and for those in a slot's buffer: by
/// the level wanted / of them without an output / past the fade's end.
/// Then the nearest instances, each with its distance, level, the levels'
/// distances and the fade: what the title asks for near the camera.
/// A float of 16 bits as one of 32.
fn half(h: u16) -> f32 {
    let (sign, exponent, fraction) = (h >> 15, (h >> 10) & 31, f32::from(h & 0x3ff));
    let v = match exponent {
        0 => fraction / 1024.0 * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + fraction / 1024.0) * 2f32.powi(i32::from(e) - 15),
    };
    if sign == 1 { -v } else { v }
}

fn levels_said(heap: u64, headers: (u64, u64), slot: &dyn Fn(u32) -> Option<(u64, u64)>) -> String {
    let read = |at: u64, bytes: &mut [u8]| crate::host::copy_mapped(bytes.as_mut_ptr(), at as *const u8, bytes.len(), false);
    let dwords = |at: u64, n: usize| -> Vec<u32> {
        let mut bytes = vec![0u8; n * 4];
        read(at, &mut bytes);
        bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    };
    let float = f32::from_bits;
    let list = dwords(headers.0, (headers.1 / 4).min(4096) as usize);
    let mut distinct: Vec<u32> = list.clone();
    distinct.sort_unstable();
    distinct.dedup();
    // [in the heap, in a slot's buffer][level]: wanted, without an output,
    // past the fade's end.
    let mut counts = [[[0u64; 3]; 5]; 2];
    // [class][level]: instances whose level has no entries, route D, route M.
    let mut routes = [[[0u64; 3]; 5]; 2];
    let (mut odd, mut no_view, mut past_view) = (0u64, 0u64, 0u64);
    // The argument records of levels' first entries (their address, and
    // the most instances their header can add in a frame), to be read
    // now and two frames on (`args_later`).
    let mut records: Vec<(u64, u32)> = Vec::new();
    let mut instances = [0u64; 2];
    // (distance, text)
    let mut near: Vec<(f32, String)> = Vec::new();
    let mut flags = std::collections::BTreeMap::<u32, u64>::new();
    for &hdr in &distinct {
        let h = dwords(heap + u64::from(hdr), 26);
        let (p, a, count) = (h[0], h[2], h[16]);
        if count == 0 || count > 1 << 16 {
            odd += 1;
            continue;
        }
        let in_slot = h[10] != 0;
        // Where the instance records are, and how many bytes are there.
        let (base, room) = if in_slot {
            let Some((address, bytes)) = slot(h[10]) else {
                no_view += 1;
                continue;
            };
            // (The view's first element is where its range starts.)
            (address, bytes)
        } else if h[11] == u32::MAX {
            odd += 1;
            continue;
        } else {
            (heap, u64::MAX)
        };
        let first = if in_slot { 0 } else { u64::from(h[11]) };
        let arch = dwords(heap + u64::from(a), 0x90 / 4);
        let camera = dwords(heap + u64::from(p) + 0x108, 4);
        *flags.entry(camera[3]).or_default() += 1;
        let lods: Vec<f32> = (0..4).map(|k| float(arch[0x48 / 4 + k])).collect();
        let (fade_start, fade_end) = (float(arch[0x58 / 4]), float(arch[0x5c / 4]));
        // (The level: [`level_of`].)
        // Entry ranges by level, the entries' base, and each level's
        // route by its first entry: 0 no entries, 1 the arguments
        // added to at once ("D"), 2 through the meshlet records ("M").
        let w = |at: usize| arch[at / 4];
        let ends = [w(0x6c), w(0x70), w(0x74), w(0x78)];
        let range = |level: usize| (if level == 0 { 0 } else { ends[level - 1] }, ends[level.min(3)]);
        let route: Vec<u8> = (0..4)
            .map(|level| {
                let (from, to) = range(level);
                if to <= from || from > 1 << 20 {
                    return 0;
                }
                let e = dwords(heap + u64::from(h[19]) + 12 * (u64::from(w(0x68)) + u64::from(from)), 3);
                if e[0] == 0 { 1 } else { 2 }
            })
            .collect();
        if records.len() < 2048 && h[9] != u32::MAX {
            for level in 0..4 {
                let (from, to) = range(level);
                if route[level] != 0 && to > from {
                    records.push((heap + u64::from(h[9]) + 20 * (u64::from(w(0x68)) + u64::from(from)), count));
                }
            }
        }
        if first.saturating_add(u64::from(count) * 64) > room {
            past_view += 1;
        }
        let records = dwords(base + first, count as usize * 16);
        for i in 0..count as usize {
            let r = &records[i * 16..i * 16 + 16];
            let d = (0..3)
                .map(|axis| float(camera[axis]) - float(r[axis * 4 + 3]))
                .map(|x| x * x)
                .sum::<f32>()
                .sqrt();
            if !d.is_finite() {
                odd += 1;
                continue;
            }
            let class = usize::from(in_slot);
            instances[class] += 1;
            let level = level_of(&lods, d);
            routes[class][level][usize::from(route[level.min(3)])] += 1;
            let c = &mut counts[class][level];
            c[0] += 1;
            let past = d >= fade_end;
            let gated = h[3 + level] == u32::MAX;
            if past {
                c[2] += 1;
            } else if gated {
                c[1] += 1;
            }
            if d < 60.0 {
                near.push((
                    d,
                    format!(
                        "{d:.1} {} level {level}{}{} of {lods:?} (fade lengths {:?}, hard {}) routes {route:?} entry ends {ends:?} fade {fade_start:.1}..{fade_end:.1} outputs {:x?} view flags {:#x} archetype {a:#x} header {hdr:#x} instance {i} of {count}: fade-in bit {} factor {:.3} (record +60 {:#x})",
                        if in_slot { "slot" } else { "heap" },
                        if past { " PAST THE FADE" } else { "" },
                        if gated { " NO OUTPUT" } else { "" },
                        (0..3).map(|k| float(w(0x30 + 4 * k))).collect::<Vec<f32>>(),
                        w(0x44) & 1,
                        &h[3..7],
                        camera[3],
                        // The fade in: the instance's bit in the array at
                        // H[hdr+52] (none there: 2), and its factor, the
                        // low half of the record's dword at +60 as a float
                        // of 16 bits.
                        if h[13] == u32::MAX {
                            2
                        } else {
                            dwords(heap + u64::from(h[13]) + ((i as u64 >> 3) & !3), 1)[0] >> (i & 31) & 1
                        },
                        half(r[15] as u16),
                        r[15],
                    ),
                ));
            }
        }
    }
    records.sort_unstable();
    records.dedup_by_key(|r| r.0);
    let now: Vec<u32> = records.iter().map(|r| dwords(r.0, 2)[1]).collect();
    let args = args_said(&records, &now);
    {
        let mut later = ARGS_LATER.lock().unwrap_or_else(|e| e.into_inner());
        if later.len() < 8 {
            later.push_back((crate::frame::current(), records, now));
        }
    }
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let by_level = |c: &[[u64; 3]; 5]| c.iter().map(|c| format!("{}/{}/{}", c[0], c[1], c[2])).collect::<Vec<_>>().join(" ");
    format!(
        "levels (worked out from the title's bytes): {} headers of {} groups ({odd} odd, {no_view} whose slot shows no buffer, {past_view} whose records pass their buffer's end); view flags {flags:x?}; by level wanted/without an output/past the fade: in the heap ({} instances) {}; in a slot's buffer ({} instances) {}; by level no entries/route D/route M: in the heap {}; in a slot's buffer {}; instance counts of the levels' argument records in title memory at the dispatch: {args}; the {} nearest of {} under 60 m: {}",
        distinct.len(),
        list.len(),
        instances[0],
        by_level(&counts[0]),
        instances[1],
        by_level(&counts[1]),
        by_level(&routes[0]),
        by_level(&routes[1]),
        near.len().min(40),
        near.len(),
        near.iter().take(40).map(|n| n.1.as_str()).collect::<Vec<_>>().join(" | "),
    )
}

/// The level of detail a prop or tree cull picks at distance `d` by its
/// archetype's level distances `lods` (A[0x48..0x54]; read from its console
/// code): the last is the highest of 3, 2, 1 whose distance is not negative,
/// else 0, and its own distance is never compared; level 0 below the first
/// distance, else the first of 1 up to the last whose distance is over `d`,
/// else the last.
pub(crate) fn level_of(lods: &[f32], d: f32) -> usize {
    let last = (1..4).rev().find(|&k| lods[k] >= 0.0).unwrap_or(0);
    if last == 0 || lods[1] < 0.0 {
        last
    } else if lods[0] >= 0.0 && lods[0] > d {
        0
    } else {
        (1..last).find(|&k| lods[k] >= 0.0 && lods[k] > d).unwrap_or(last)
    }
}

/// Small buffers watched dispatches write, to be looked at again: the
/// program, the view's place, the address, bytes, the frame of the dispatch
/// and the title's dwords then.
type Later = (String, (u8, u32), u64, usize, u64, Vec<u32>);
static LATER: std::sync::Mutex<std::collections::VecDeque<Later>> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// For [`State::dispatch_views`]: the title's dwords of the small buffers
/// noted six frames or more ago, beside what they were at the dispatch. A
/// counter the card added to that still reads as it did was not brought
/// back (or the title has written it since).
/// Argument records noted by [`levels_said`]: the frame, each record's
/// address and its header's instances, and the instance counts then.
type ArgsLater = (u64, Vec<(u64, u32)>, Vec<u32>);
static ARGS_LATER: std::sync::Mutex<std::collections::VecDeque<ArgsLater>> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// Of instance counts read from argument records: how many are 0, how
/// many are over what their header can add in one frame (a count the
/// card went on adding to: nobody set it back to 0 there), the most, and
/// the sum.
fn args_said(records: &[(u64, u32)], counts: &[u32]) -> String {
    let zero = counts.iter().filter(|&&c| c == 0).count();
    let over = records.iter().zip(counts).filter(|(r, c)| **c > r.1.saturating_mul(4)).count();
    let most = counts.iter().copied().max().unwrap_or(0);
    let sum: u64 = counts.iter().map(|&c| u64::from(c)).sum();
    format!("{} records, {zero} zero, {over} over four times their header's instances, the most {most}, sum {sum}", records.len())
}

/// The same records two frames or more after their dispatch: what the
/// card's adding left in title memory, if it came back.
fn args_later(frame: u64) {
    let due: Vec<ArgsLater> = {
        let mut later = ARGS_LATER.lock().unwrap_or_else(|e| e.into_inner());
        let n = later.iter().take_while(|l| l.0 + 2 <= frame).count();
        later.drain(..n).collect()
    };
    for (then, records, before) in due {
        let now: Vec<u32> = records
            .iter()
            .map(|r| {
                let mut bytes = [0u8; 8];
                crate::host::copy_mapped(bytes.as_mut_ptr(), r.0 as *const u8, 8, false);
                u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
            })
            .collect();
        let changed = now.iter().zip(&before).filter(|(a, b)| a != b).count();
        tracing::info!(
            frame,
            dispatched = then,
            changed,
            "the levels' argument records: instance counts in title memory at the dispatch: {}; now: {}",
            args_said(&records, &before),
            args_said(&records, &now),
        );
    }
}

fn later_said(frame: u64) {
    let due: Vec<Later> = {
        let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
        let n = later.iter().take_while(|l| l.4 + 6 <= frame).count();
        later.drain(..n).collect()
    };
    for (name, at, address, n, then, before) in due {
        let mut bytes = [0u8; 64];
        crate::host::copy_mapped(bytes.as_mut_ptr(), address as *const u8, n, false);
        let now: Vec<u32> = bytes[..n].chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        tracing::info!(
            frame,
            dispatched = then,
            address = format_args!("{address:#x}"),
            same = now == before,
            "a watched dispatch's small buffer {name} Uav {at:?}: the title's dwords at the dispatch {before:x?}, now {now:x?}"
        );
    }
}

/// For [`State::dispatch_views`]: of a texture the title placed at `address`
/// and a watched program reads, its console layout, its host copy's state
/// and what that copy was filled from, and the digest of its title memory
/// now (the same as the copy's when the copy is up to date and holds it
/// from the first level). With `VICTORY_DISPATCH_VIEWS_DUMP=<folder>` the
/// title memory's bytes are written there, a file each time.
#[cfg(feature = "diagnostics")]
fn placed_said(name: &str, at: (u8, u32), address: u64, resource: &[u32; 14], frame: u64) -> String {
    let Some(this) = crate::resource::texture_at_made(address, resource) else {
        return ", no resource made for it".to_owned();
    };
    let Some((layout, memory, size)) = crate::resource::title_texture(this) else {
        return ", no layout for it".to_owned();
    };
    let mut bytes = vec![0u8; size];
    crate::host::copy_mapped(bytes.as_mut_ptr(), memory as *const u8, size, false);
    let now = crate::texture::digest(&bytes);
    let held = crate::resource::texture_held(this).map(|(level, digest)| (level, digest.0));
    let mut said = format!(
        ", layout {:?} block {:?} mips {} (tail from {}), {size} bytes; host copy (state, bytes, address) {:?}, filled from (level, digest) {held:x?}; title memory now {:x}",
        layout.desc,
        layout.block,
        layout.mips.len(),
        layout.first_tail_mip,
        crate::resource::copy_state(this),
        now.0,
    );
    if let Some(folder) = std::env::var_os("VICTORY_DISPATCH_VIEWS_DUMP") {
        let file = std::path::Path::new(&folder).join(format!("{name}-{}-{}-f{frame}-{address:x}.bin", at.0, at.1));
        match std::fs::write(&file, &bytes) {
            Ok(()) => said += &format!("; written to {}", file.display()),
            Err(e) => said += &format!("; not written: {e}"),
        }
    }
    said
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature refused");
        return None;
    }
    let signature = signature?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    epoch: u64,
    ready: Vec<((usize, usize, bool, usize), bool)>,
    /// The part of the list it was made in ([`State::part`]).
    part: u32,
}

/// Since the last frame-rate line: draws and dispatches whose table was made
/// in a part of their list ahead of a cut at a wait.
pub(crate) static CUT_TABLES: AtomicU64 = AtomicU64::new(0);

/// A draw's table was made by a part of its list ahead of a cut: whether it
/// is made again (`VICTORY_CUT_TABLES=1`; off unless set: used as it is, as
/// before). Counted either way.
///
/// A list is cut at its waits for memory values into host lists that are
/// submitted, land and are reset each on its own (`crate::list::cut`). Their
/// dynamic slots stay with the last part until it has run, but the constant
/// buffers a table shows lie in scratch memory of the host list that
/// recorded them (`HostList::scratch_held`), and that list gives its chunks
/// back when it is reset, after its own part ran: the next list to ask takes
/// them and writes its own constants there at its submission. A part behind
/// the cut stands at its wait meanwhile, or is on the card, and its draws
/// that found the table read that list's constants.
fn made_before_a_cut() -> bool {
    CUT_TABLES.fetch_add(1, Ordering::Relaxed);
    cut_tables()
}

/// Whether a table made in part `made` of its list is used as it is by a
/// draw of part `now`: always in the same part; else unless `again` says it
/// is made again ([`made_before_a_cut`], asked only then).
fn found_again(made: u32, now: u32, again: impl FnOnce() -> bool) -> bool {
    made == now || !again()
}

#[cfg(test)]
mod cut_tables_tests {
    use super::*;

    /// A table is found as it is within its part; behind a cut it is made
    /// again only with the switch, and the cut is counted either way.
    #[test]
    fn tables_ahead_of_a_cut_are_made_again_only_with_the_switch() {
        let asked = &std::cell::Cell::new(0);
        let ask = |on: bool| {
            move || {
                asked.set(asked.get() + 1);
                on
            }
        };
        assert!(found_again(3, 3, ask(true)));
        assert_eq!(asked.get(), 0, "not asked within a part");
        assert!(found_again(2, 3, ask(false)));
        assert!(!found_again(2, 3, ask(true)));
        assert_eq!(asked.get(), 2);
        let before = CUT_TABLES.load(Ordering::Relaxed);
        let _ = made_before_a_cut();
        assert!(CUT_TABLES.load(Ordering::Relaxed) > before);
        // Off unless set.
        if std::env::var_os("VICTORY_CUT_TABLES").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!cut_tables());
        }
    }

    /// A cut begins another part; setting the title's state again for
    /// another reason (a pass of ours, `VICTORY_PLANE_NOW`) does not.
    #[cfg(windows)]
    #[test]
    fn only_a_cut_begins_another_part() {
        let Some(host) = crate::host::host() else {
            return; // no host GPU here
        };
        let mut state = State::default();
        let list = host.new_list().unwrap();
        state.replay(&list);
        assert_eq!(state.part, 0);
        state.replay_after_cut(&list);
        state.replay_after_cut(&list);
        assert_eq!(state.part, 2);
        list.close();
    }
}

/// `VICTORY_CUT_TABLES` ([`made_before_a_cut`]).
fn cut_tables() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_CUT_TABLES") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CUT_TABLES"))
}

/// For the frame-rate line: draws that found a table made ahead of a cut.
#[cfg(feature = "diagnostics")]
pub(crate) fn cut_tables_log(frames: f64) {
    let cut = CUT_TABLES.swap(0, Ordering::Relaxed);
    if cut > 0 {
        let again = if cut_tables() { "made again" } else { "used as they were" };
        tracing::info!(
            "tables made ahead of a cut at a wait, found by a draw behind it: {cut} ({:.2} per frame), {again} \
             (VICTORY_CUT_TABLES)",
            cut as f64 / frames
        );
    }
}

/// The frame [`PASS_FRAME_NANOS`] counts for, and the nanoseconds its runs
/// of the pass over textures picked by index took ([`texspk_pass_ms`]).
static PASS_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static PASS_FRAME_NANOS: AtomicU64 = AtomicU64::new(0);
/// Runs of that pass that stopped with slots left while the cap was on,
/// since the start.
static PASS_CUT: AtomicU64 = AtomicU64::new(0);

/// The milliseconds a frame's runs of the pass over textures picked by index
/// take together at most (`VICTORY_TEXSPK_PASS_MS=<n>`, 1 to 1000; unset or
/// 0: each run within `VICTORY_TEXTURE_STAGE_MS` alone, as before). The
/// slots left wait for the next frame's runs, as those past a run's time do
/// now; runs before a bake keep their own budget. From VIctory-NVIDIA
/// 64d4931 (foxhound's PR #13): with 8 ms on an RTX 4090 the mean went from
/// 39.4 to 47.0 fps walking. A texture picked by index may show a frame or
/// more later in a burst. With the value set, `VICTORY_AB=<s>,VICTORY_TEXSPK`
/// flips the cap while the title runs.
fn texspk_pass_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_TEXSPK_PASS_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(|ms| ms.min(1000))
    })
}

/// A run's time within the frame's cap of `cap_ms` milliseconds when the
/// frame's runs took `spent_ns` nanoseconds already: no more than `span`.
fn pass_span_left(span: std::time::Duration, cap_ms: u64, spent_ns: u64) -> std::time::Duration {
    let cap = std::time::Duration::from_millis(cap_ms);
    span.min(cap.saturating_sub(std::time::Duration::from_nanos(spent_ns)))
}

#[cfg(test)]
mod texspk_tests {
    #[test]
    fn a_frames_pass_runs_share_the_texspk_cap() {
        use super::pass_span_left;
        use std::time::Duration;
        let ms = Duration::from_millis;
        assert_eq!(pass_span_left(ms(16), 8, 0), ms(8));
        assert_eq!(pass_span_left(ms(4), 8, 0), ms(4));
        assert_eq!(pass_span_left(ms(16), 8, 5_000_000), ms(3));
        assert_eq!(pass_span_left(ms(16), 8, 9_000_000), Duration::ZERO);
    }
}

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// Whether a draw's table whose constant buffers are all in title memory in
/// place on 256 bytes keeps the title's slots ([`State::constants_direct`]):
/// `VICTORY_CBV_DIRECT=1`, off by default (on in ReVIctory, 8fa87b7; off
/// here so that a run without it is the run before it). Off: every table
/// with a constant buffer is made afresh in dynamic slots, its constant
/// buffers copied at submission, as before. With
/// `VICTORY_AB=<s>,VICTORY_CBV_DIRECT` (diagnostics builds) on and off while
/// the title runs. Never with renderer port 5 (`tables`). Without the
/// loader's `VICTORY_TITLE_CBV_ALIGN=256` few constant buffers are on 256
/// bytes, so few tables stay direct: ~18,000 tables with constant buffers a
/// frame of the city made afresh, and ~11,000 constant copies, were what it
/// is for (agents-1129 02-translators-tables F10).
fn cbv_direct() -> bool {
    static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if let Some(bit) = crate::ab::bit("VICTORY_CBV_DIRECT") {
            return Err(bit);
        }
        Ok(std::env::var_os("VICTORY_CBV_DIRECT").is_some_and(|v| v == "1"))
    });
    match *asked {
        Ok(on) => on,
        #[cfg(feature = "diagnostics")]
        Err(bit) => crate::ab::on(bit),
        #[cfg(not(feature = "diagnostics"))]
        Err(_) => false,
    }
}

/// Whether [`cbv_direct`] is on, or changes in this run (`VICTORY_AB`): its
/// line is said.
fn cbv_direct_named() -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::ab::bit("VICTORY_CBV_DIRECT").is_some() {
        return true;
    }
    cbv_direct()
}

/// Why a draw's table with constant buffers was made afresh with
/// [`cbv_direct`] on, in the order of [`DIRECT_WHY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Afresh {
    /// A constant buffer not in title memory in place (a host copy), or of
    /// no memory the layer knows.
    NotInPlace,
    /// One in place, not on 256 bytes.
    Unaligned,
    /// Its title slot was made from the same record with another copy
    /// ([`crate::descriptor::host::HostHeap::shows_or_unmade`]).
    Stale,
    /// The shader picks slots of the table by an index it computes.
    Indexed,
    /// Not a table of a view heap the host mirrors, or a constant buffer's
    /// slot past the host's heap.
    Heap,
    /// A slot read as a constant buffer holding no constant buffer view (or
    /// one of no bytes), a view reaching past its memory, a view shown in
    /// another format, or a slot of the table past the host's heap.
    Other,
}

const DIRECT_WHY: [&str; 6] =
    ["not in place", "not on 256 bytes", "slot shows an older copy", "slots picked by index", "not a view heap's or past the host's", "other"];

/// Since the last line, while [`cbv_direct_named`]: tables with constant
/// buffers kept at the title's slots, then those made afresh by why
/// ([`Afresh`]); then the constant buffers of tables made afresh copied into
/// upload memory of ours ([`DirectNote`]: not in place, in place not on 256
/// bytes, in place on 256); then root constant buffers copied (not on 256
/// bytes), and bound where they are (on 256).
const DIRECT_COUNTS: usize = 12;
static DIRECT: [AtomicU64; DIRECT_COUNTS] = [const { AtomicU64::new(0) }; DIRECT_COUNTS];

/// What [`direct_note`] counts besides tables ([`DIRECT`]'s places 7 on).
#[derive(Clone, Copy)]
enum DirectNote {
    /// A table's constant buffer copied: not in title memory in place.
    CopiedNotInPlace = 7,
    /// Copied: in place, not on 256 bytes.
    CopiedUnaligned,
    /// Copied: in place on 256, its table made afresh for another reason.
    CopiedAligned,
    /// A root constant buffer copied: not on 256 bytes on the host.
    RootCopied,
    /// A root constant buffer bound where it is: on 256.
    RootBound,
}

std::thread_local! {
    /// [`DIRECT`] of this thread, added in every 512 notes: a table is
    /// counted on the translating threads at ~18,000 a frame, which an
    /// atomic each would make them wait on each other's.
    static DIRECT_HERE: std::cell::Cell<([u32; DIRECT_COUNTS], u32)> = const { std::cell::Cell::new(([0; DIRECT_COUNTS], 0)) };
}

fn direct_add(at: usize) {
    DIRECT_HERE.with(|here| {
        let (mut counts, mut all) = here.get();
        counts[at] += 1;
        all += 1;
        if all >= 512 {
            for (total, n) in DIRECT.iter().zip(counts).filter(|&(_, n)| n > 0) {
                total.fetch_add(u64::from(n), Ordering::Relaxed);
            }
            (counts, all) = ([0; DIRECT_COUNTS], 0);
        }
        here.set((counts, all));
    });
}

/// A table with constant buffers was kept at the title's slots (`None`) or
/// made afresh, for why.
fn direct_count(why: Option<Afresh>) {
    direct_add(why.map_or(0, |w| w as usize + 1));
}

/// One of [`DirectNote`], when its line is said (nothing counted otherwise).
fn direct_note(note: DirectNote) {
    if cbv_direct_named() {
        direct_add(note as usize);
    }
}

/// [`direct_note`] for a table's constant buffer at `address` of `size`
/// bytes about to be copied.
fn direct_note_copy(address: u64, size: u32) {
    if !cbv_direct_named() {
        return;
    }
    let note = match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
        None => DirectNote::CopiedNotInPlace,
        Some(s) if !s.gpu(address).is_multiple_of(256) => DirectNote::CopiedUnaligned,
        Some(_) => DirectNote::CopiedAligned,
    };
    direct_add(note as usize);
}

/// Whether the host's constant buffer view of `size` bytes (whole 256s,
/// [`crate::descriptor::host::constant_bytes`]) at an address with `left`
/// bytes of its memory after it stays inside that memory.
fn direct_fits(left: u64, size: u32) -> bool {
    u64::from(crate::descriptor::host::constant_bytes(size)) <= left
}

/// The line of [`direct_line`] for these counts per frame.
fn direct_text(per_frame: &[f64; DIRECT_COUNTS]) -> String {
    let afresh: f64 = per_frame[1..7].iter().sum();
    let why: Vec<String> = DIRECT_WHY.iter().zip(&per_frame[1..7]).map(|(name, n)| format!("{name} {n:.0}")).collect();
    let n = |note: DirectNote| per_frame[note as usize];
    let copied = n(DirectNote::CopiedNotInPlace) + n(DirectNote::CopiedUnaligned) + n(DirectNote::CopiedAligned);
    format!(
        "constant buffers per frame (VICTORY_CBV_DIRECT): tables holding them {:.0} kept at the title's slots (read in place), {afresh:.0} made afresh \
         ({}); tables' constant buffers copied into upload memory of ours {copied:.0} (not in place {:.0}, in place but not on 256 bytes {:.0}, \
         in place on 256 in a table made afresh for another reason {:.0}); root constant buffers copied {:.0} (not on 256 bytes), bound where they are {:.0} \
         (on 256) (kept and made afresh counted only while it is on, with VICTORY_AB; the copies in either half)",
        per_frame[0],
        why.join(", "),
        n(DirectNote::CopiedNotInPlace),
        n(DirectNote::CopiedUnaligned),
        n(DirectNote::CopiedAligned),
        n(DirectNote::RootCopied),
        n(DirectNote::RootBound),
    )
}

/// For the frame-rate line, a few times a second: tables with constant
/// buffers kept direct against made afresh, and why ([`cbv_direct`]).
pub(crate) fn direct_line(frames: f64) {
    if !cbv_direct_named() {
        return;
    }
    let per_frame = DIRECT.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames.max(1e-9));
    tracing::info!("{}", direct_text(&per_frame));
}

#[cfg(test)]
mod direct_tests {
    use super::*;

    #[test]
    fn a_direct_view_stays_inside_its_memory() {
        // Whole 256s: 16 bytes take 256, 272 take 512.
        assert!(direct_fits(256, 16));
        assert!(direct_fits(256, 256));
        assert!(!direct_fits(255, 16));
        assert!(!direct_fits(511, 272));
        assert!(direct_fits(512, 272));
        // At most 64 KiB whatever the title's size says.
        assert!(direct_fits(64 << 10, u32::MAX));
    }

    #[test]
    fn the_line_names_each_why() {
        let text = direct_text(&[16_000.0, 300.0, 200.0, 10.0, 50.0, 40.0, 100.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert!(text.contains("16000 kept at the title's slots (read in place), 700 made afresh"), "{text}");
        assert!(text.contains("not in place 300, not on 256 bytes 200, slot shows an older copy 10"), "{text}");
        assert!(text.contains("other 100"), "{text}");
        assert!(text.contains("upload memory of ours 6 (not in place 1, in place but not on 256 bytes 2"), "{text}");
        assert!(text.contains("root constant buffers copied 4 (not on 256 bytes), bound where they are 5"), "{text}");
        assert_eq!(DIRECT_WHY.len(), Afresh::Other as usize + 1);
        assert_eq!(DirectNote::CopiedNotInPlace as usize, DIRECT_WHY.len() + 1);
        assert_eq!(DirectNote::RootBound as usize, DIRECT_COUNTS - 1);
    }

    #[test]
    fn counts_reach_the_line_in_steps() {
        // (This test's thread alone: its own counts.)
        let before = DIRECT[2].load(Ordering::Relaxed);
        for _ in 0..511 {
            direct_count(Some(Afresh::Unaligned));
        }
        assert_eq!(DIRECT[2].load(Ordering::Relaxed), before);
        direct_count(None);
        assert!(DIRECT[2].load(Ordering::Relaxed) >= before + 511);
    }

    #[test]
    fn off_unless_asked() {
        // No variable in the test's environment: as before.
        if std::env::var_os("VICTORY_CBV_DIRECT").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!cbv_direct());
            assert!(!cbv_direct_named());
        }
    }
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

/// What a shader reads (and writes) through `view`, brought up to date for
/// it. `written`: whether its code can write through this view
/// ([`TableGroup::written`]; true where that is not known).
fn readable(list: &HostList, kind: ResourceType, view: &View, written: bool) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards. Nor does one
            // that stores, but not through this view ([`written_views`]).
            let stores = STORES.get();
            if !write_skip() || stores && (written || !written_views()) {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, 0);
                crate::gpu_ro::shader_writes(&shadow, list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    let (n, bytes) = if stores {
                        (C::TableViewWritesLeftOut, C::TableViewWritesLeftOutBytes)
                    } else {
                        (C::GpuWritesLeftOut, C::GpuWritesLeftOutBytes)
                    };
                    add(n, 1);
                    add(bytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, desc), ResourceType::Srv) => {
            // Such a view read in place, where the host can view that
            // texture in the view's format (`crate::resource::cast`).
            if crate::resource::cast::read(list, *resource as This, desc.map(|d| d[0])) {
                return;
            }
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source));
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(*resource as This, false, false);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::list::ensure_state(list, *resource as This, state);
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            crate::resource::cast::written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `VICTORY_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        // SAFETY: an open list on a device that supports depth bounds.
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

/// The longest wait, in milliseconds, between two looks at a texture slot
/// whose memory is not there yet (`VICTORY_TEXTURE_LOOK_MS`; unset: about
/// four seconds counted in passes, as before). The looks back off 1, 2, 4,
/// ... frames up to it. Measured (run light-22, `crate::texlate`): from
/// the last look that found a slot's memory away to its upload, half under
/// 0.5 s but nine in ten under 32 s: the memory had come long before.
fn look_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = std::env::var("VICTORY_TEXTURE_LOOK_MS").ok()?.trim().parse::<u64>().ok().filter(|&ms| ms > 0)?;
        tracing::info!(ms, "texture slots waiting for their memory are looked at at least this often (VICTORY_TEXTURE_LOOK_MS)");
        Some(ms)
    })
}

/// The milliseconds of a frame lately (a mean over the last frames), from
/// the pass's frame number and clock.
fn frame_ms(frame: u64, now: u64) -> u64 {
    use std::sync::Mutex;
    static LAST: Mutex<(u64, u64, f64)> = Mutex::new((0, 0, 50.0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let (was_frame, was_ms, mean) = *last;
    if frame > was_frame {
        if was_frame != 0 {
            let each = now.saturating_sub(was_ms) as f64 / (frame - was_frame) as f64;
            last.2 = mean * 0.9 + each.clamp(1.0, 2000.0) * 0.1;
        }
        last.0 = frame;
        last.1 = now;
    }
    (last.2 as u64).max(1)
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::staging_budget_per_frame;

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }

    /// The bake's decoration records: the range at byte 0x78 of its
    /// constants, only a plausible one.
    #[test]
    fn a_bakes_record_range_is_read_at_0x78() {
        use super::bake_record_range;
        let mut constants = vec![0u32; 0x80 / 4];
        assert_eq!(bake_record_range(&constants), None);
        constants[0x78 / 4] = 3;
        constants[0x7c / 4] = 7;
        assert_eq!(bake_record_range(&constants), Some((3, 7)));
        // Empty, reversed, implausibly long, or not there.
        constants[0x7c / 4] = 3;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 2;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 257;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 256;
        assert_eq!(bake_record_range(&constants), Some((3, 259)));
        assert_eq!(bake_record_range(&constants[..0x78 / 4 + 1]), None);
    }

    /// Slot numbers among a bake's words: each once in the order they come,
    /// not 0, only those that hold a texture view, at most 1,024.
    #[test]
    fn bake_candidates_are_texture_slots_once() {
        use super::bake_candidates;
        let words = vec![12, 0, 9, 12, 0x3f80_0000, 5, 9, 7];
        assert_eq!(bake_candidates(words, |w| w < 1000 && w != 7), vec![12, 9, 5]);
        let many: Vec<u32> = (1..3000).rev().collect();
        let got = bake_candidates(many, |_| true);
        assert_eq!(got.len(), 1024);
        assert_eq!(got.first(), Some(&2999));
        assert!(bake_candidates(vec![0, 0], |_| true).is_empty());
    }

    /// The pass ahead of a bake keeps its four programs; the sources are
    /// brought up to date for those and the other decoration blends.
    #[test]
    fn bake_source_shaders_hold_the_pass_ones() {
        use super::{BAKE_PIXEL_SHADERS, BAKE_SOURCE_SHADERS};
        assert!(BAKE_PIXEL_SHADERS.iter().all(|h| BAKE_SOURCE_SHADERS.contains(h)));
        assert!(BAKE_SOURCE_SHADERS.iter().all(|h| h.len() == 16));
    }

    /// By name (`VICTORY_BAKE_BY_NAME=1`), as by hash: the bake programs
    /// get the pass ahead and their sources, the blends their sources alone.
    #[test]
    fn bake_programs_are_known_by_name_as_by_hash() {
        use super::bake_family;
        assert_eq!(bake_family(Some("PS_BakeDecorations_1010_b1e4d949_Wrapped")), (true, true));
        assert_eq!(bake_family(Some("PS_BakeDecorations_0000_b1e4d949_Wrapped")), (true, true));
        assert_eq!(bake_family(Some("PS_DecorationBlend_0011_ff00f5de_Wrapped")), (false, true));
        assert_eq!(bake_family(Some("PS_PedSkin_0001")), (false, false));
        assert_eq!(bake_family(None), (false, false));
    }
}

#[cfg(test)]
mod written_view_tests {
    use super::{RootIndexedView, TablePlan, Written};
    use victory_shader::{ResourceType, RootType, UsedResource};

    fn used(kind: ResourceType, slot: u8, at: u32) -> UsedResource {
        UsedResource { kind, root: RootType::Table, table_offset_dwords: at, lower_bound: 0, stride: 4, dwords: 4, user_data: slot, slot }
    }

    /// Of a program that stores into the second of its views, only the
    /// second's range is to be looked for; a view picked in another table at
    /// a computed index is any of that table's; one picked from the heap,
    /// every view.
    #[test]
    fn only_the_entries_a_program_writes_through_are_written() {
        let entries = [
            used(ResourceType::Uav, 1, 0),
            used(ResourceType::Uav, 1, 8),
            used(ResourceType::Srv, 1, 16),
            used(ResourceType::Uav, 2, 0),
            used(ResourceType::Uav, 2, 8),
        ];
        let picked = RootIndexedView { table_slot: 2, constant_slot: 0, constant_dword: 0, byte_offset: 0, shift: 5 };
        let written = Written { table_views: vec![(1, 1)], ..Written::default() };
        let plan = TablePlan::new(&entries, &[picked], &written);
        let flags: Vec<Vec<bool>> = plan.groups.iter().map(|g| g.written.clone()).collect();
        assert_eq!(flags, [vec![false, true, false], vec![false, false]]);
        assert!(!plan.groups[0].written_at(0) && plan.groups[0].written_at(1));
        assert!(!plan.groups[1].indexed_written && !plan.groups[1].written_at(5));

        let written = Written { tables: vec![2], ..Written::default() };
        let plan = TablePlan::new(&entries, &[picked], &written);
        assert_eq!(plan.groups[0].written, [false, false, false]);
        assert_eq!(plan.groups[1].written, [true, true]);
        assert!(plan.groups[1].indexed_written && plan.groups[1].written_at(5));

        let written = Written { any: true, ..Written::default() };
        let plan = TablePlan::new(&entries, &[picked], &written);
        assert!(plan.groups.iter().all(|g| g.indexed_written && g.written.iter().all(|&w| w)));
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}

/// A source of a decoration bake that could not be brought up to date
/// (`State::bring_bake_sources`, its count `failed`): said for the first 96,
/// with why, so that one run tells which of the three it is.
fn bake_source_failed(index: u32, view: &View, why: &'static str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 96 {
        tracing::info!(index, why, "a decoration bake's source could not be brought up to date: {view:?}");
    }
}
