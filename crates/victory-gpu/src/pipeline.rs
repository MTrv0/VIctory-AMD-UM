//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    /// The full BLAKE3 of the container.
    full: [u8; 32],
    /// The container's bytes, in memory or let go ([`held`]): read them
    /// through [`Shader::bytes`].
    held: held::Held,
    /// The name its build left in it ([`named`]), found before its bytes go.
    name: OnceLock<Option<Box<str>>>,
    /// A compute program of the structure builder ([`of_builder`]).
    #[cfg(windows)]
    builder: bool,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Its part in the light probe (`crate::lightprobe`).
    #[cfg(windows)]
    pub(crate) probe: Option<crate::lightprobe::Role>,
    /// A compute program whose views are logged at its dispatches
    /// (`VICTORY_DISPATCH_VIEWS`, [`watched`]): its name.
    #[cfg(windows)]
    pub(crate) watched: Option<String>,
    /// Its part in the prop culls' chain, probed on the card
    /// (`VICTORY_CULL_PROBE`, `crate::probe::cull`).
    #[cfg(all(windows, feature = "diagnostics"))]
    pub(crate) chain: Option<crate::probe::cull::Role>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// The pixel program translated for the console's quad sample mask
    /// ([`quad`]): a second shader of the same container, outside the table.
    #[cfg(windows)]
    quad_mask: bool,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// What the shader table and the pipeline library keep in memory:
/// containers in memory now and their bytes, translations whose host code is
/// in memory now and its bytes ([`held`]: what is not read for a while goes),
/// the bytes of the library's file (kept whole while the library lives) and
/// what its last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        held::IN_MEMORY[0].load(Relaxed),
        held::IN_MEMORY[1].load(Relaxed),
        held::IN_MEMORY[2].load(Relaxed),
        held::IN_MEMORY[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// Since the start ([`held`]): bytes of containers let go, of host code let
/// go, of containers read back from the spill file, of host code read back
/// (from its shader cache entry, or translated again).
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn let_go() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    held::LET_GO.each_ref().map(|n| n.load(Relaxed))
}

/// `VICTORY_SHADER_BYTES_DROP`, `VICTORY_DXIL_FROM_DISK` and
/// `VICTORY_SHADER_SPILL`, each on unless `0` ([`held`]).
fn switch(on: &OnceLock<bool>, name: &str) -> bool {
    *on.get_or_init(|| std::env::var_os(name).is_none_or(|v| v != "0"))
}

fn rules() -> held::Rules {
    static CONTAINERS: OnceLock<bool> = OnceLock::new();
    static DXIL: OnceLock<bool> = OnceLock::new();
    held::Rules {
        containers: switch(&CONTAINERS, "VICTORY_SHADER_BYTES_DROP"),
        dxil: switch(&DXIL, "VICTORY_DXIL_FROM_DISK"),
    }
}

/// The run's spill file of containers in the shader cache folder
/// (`VICTORY_SHADER_SPILL`); none without the folder.
#[cfg(windows)]
fn spill() -> Option<&'static held::Spill> {
    static ON: OnceLock<bool> = OnceLock::new();
    static SPILL: OnceLock<Option<held::Spill>> = OnceLock::new();
    if !switch(&ON, "VICTORY_SHADER_SPILL") {
        return None;
    }
    if let Some(spill) = SPILL.get() {
        return spill.as_ref();
    }
    let dir = crate::shader_cache::folder()?;
    SPILL
        .get_or_init(|| {
            let path = dir.join(format!("containers-{}.spill", std::process::id()));
            match held::Spill::create(&path) {
                Ok(spill) => {
                    tracing::info!(path = %path.display(), "shader containers not read for a while go to this file (VICTORY_SHADER_SPILL=0: they stay in memory unless they translated)");
                    Some(spill)
                }
                Err(e) => {
                    tracing::warn!(%e, path = %path.display(), "no spill file of shader containers: only those that translated are let go");
                    None
                }
            }
        })
        .as_ref()
}
#[cfg(not(windows))]
fn spill() -> Option<&'static held::Spill> {
    None
}

/// Lets go of the bytes no one has read for [`held::IDLE_MS`], every two
/// seconds on a thread of its own (the host's sweep starts it).
#[cfg(windows)]
fn start_letting_go() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let rules = rules();
    if !rules.containers && !rules.dxil {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-shader-bytes".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's own.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let_go_idle(rules);
            }
        });
    });
}

#[cfg(windows)]
fn let_go_idle(rules: held::Rules) {
    let all: Vec<Arc<Shader>> = {
        let shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
        shaders.iter().flat_map(|s| s.values().cloned()).collect()
    };
    let now = held::now_ms();
    let spill = spill();
    let mut freed = 0;
    for s in all {
        // Its name is all some reports want of it.
        if s.name.get().is_none()
            && let Some(bytes) = s.held.peek()
        {
            let _ = s.name.set(named(&bytes).map(Into::into));
        }
        let translated = s.translated.get().map(Option::is_some);
        freed += s.held.let_go(now, held::IDLE_MS, translated, spill, rules);
    }
    if freed > 0 {
        let [containers, dxil, back, dxil_back] = let_go();
        tracing::debug!(freed, containers, dxil, back, dxil_back, "shader bytes not read for a while let go");
    }
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            #[cfg(windows)]
            if crate::device::refused::matching::on() {
                use victory_shader::{Container, FourCC};
                let programs = Container::parse(bytes).ok().and_then(|c| {
                    let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
                    victory_shader::native_programs(part.data).ok()
                });
                crate::device::refused::matching::created(&programs.unwrap_or_default());
            }
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                full: *full.as_bytes(),
                held: held::Held::new(bytes, *full.as_bytes()),
                name: OnceLock::new(),
                #[cfg(windows)]
                builder: of_builder_container(stage, bytes),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                probe: crate::lightprobe::on().then(|| crate::lightprobe::role(bytes)).flatten(),
                #[cfg(windows)]
                watched: (stage == "compute").then(|| watched(bytes)).flatten(),
                #[cfg(all(windows, feature = "diagnostics"))]
                chain: (stage == "compute").then(|| named(bytes).and_then(crate::probe::cull::role)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                quad_mask: false,
            })
        })
        .clone()
}

/// The quad sample mask's form of pixel shader `ps` ([`quad`]), one per
/// container: its own translation (`crate::shader_cache::host_shader_quad_masked`),
/// the plain one untouched. Kept for the run (not let go: few programs are
/// drawn under a mask). `None` if the container is let go and does not read
/// back.
#[cfg(windows)]
fn quad_shader(ps: &Arc<Shader>) -> Option<Arc<Shader>> {
    static QUAD_SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);
    let mut shaders = QUAD_SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    let shaders = shaders.get_or_insert_with(HashMap::new);
    if let Some(s) = shaders.get(&ps.full) {
        return Some(s.clone());
    }
    let bytes = ps.bytes()?;
    let s = Arc::new(Shader {
        stage: ps.stage,
        hash: format!("{}q", ps.hash),
        full: ps.full,
        held: held::Held::new(&bytes, ps.full),
        name: OnceLock::new(),
        builder: false,
        ambient: ps.ambient,
        probe: ps.probe,
        watched: None,
        #[cfg(feature = "diagnostics")]
        chain: None,
        translated: OnceLock::new(),
        quad_mask: true,
    });
    shaders.insert(ps.full, s.clone());
    Some(s)
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let Some(container) = self.bytes() else {
                    tracing::error!(stage = self.stage, hash = %self.hash, "shader not translated: its container was let go and does not read back; its pipelines' draws are dropped");
                    return None;
                };
                let done = {
                    let _translation = crate::timeline::span("pipeline: translate a shader");
                    translate(&container, self.quad_mask)
                };
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &container[..]);
                    if let Ok((t, _)) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                drop(container);
                // The host code is held beside it, to be let go once no
                // build has wanted it for a while (`Shader::dxil`).
                let done = done.map(|(mut t, entry)| {
                    self.held.set_dxil(std::mem::take(&mut t.host.dxil), entry);
                    t
                });
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        half_views = t.host.half_views.len(),
                        "shader translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }

    /// The translation's host code (DXIL), for a host pipeline being built:
    /// from memory, else read back from its shader cache entry, else
    /// translated again ([`held`]); `None` if the shader does not translate
    /// (or, logged, the code cannot be had again). Never per draw.
    pub(crate) fn dxil(&self) -> Option<Arc<[u8]>> {
        self.translated()?;
        let quad = self.quad_mask;
        self.held.dxil(spill(), crate::shader_cache::entry_dxil, |c| {
            let again = if quad {
                crate::shader_cache::host_shader_quad_masked(c)
            } else {
                crate::shader_cache::host_shader(c)
            };
            again.ok().map(|(h, _)| h.dxil)
        })
    }
}

impl Shader {
    /// The container's bytes: from memory, or read back from the spill file
    /// ([`held`]). `None`, logged, only if they were let go without it or do
    /// not read back.
    pub(crate) fn bytes(&self) -> Option<Arc<[u8]>> {
        let bytes = self.held.container(spill());
        if bytes.is_none() {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                tracing::warn!(stage = self.stage, hash = %self.hash, "a shader container was let go (VICTORY_SHADER_BYTES_DROP) and is not in the spill file: what wanted it goes without");
            }
        }
        bytes
    }

    /// The container's length (it may be let go).
    pub(crate) fn len(&self) -> usize {
        self.held.len()
    }

    /// The name the title's build left in its container ([`named`]).
    pub(crate) fn name_kept(&self) -> Option<&str> {
        self.name
            .get_or_init(|| self.bytes().and_then(|b| named(&b).map(Into::into)))
            .as_deref()
    }
}

#[cfg(windows)]
impl Shader {
    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let bytes = self.bytes()?;
        let c = Container::parse(&bytes).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

/// A translation and the shader cache entry its host code lies in; `quad`:
/// the quad sample mask's form ([`quad_shader`]).
#[cfg(windows)]
fn translate(container: &[u8], quad: bool) -> Result<(Translated, Option<std::path::PathBuf>), String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let (host, entry) = if quad {
        crate::shader_cache::host_shader_quad_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views, &host.written).with_halves(&host.half_views);
    Ok((
        Translated {
            host,
            threads,
            used,
            tables,
            stores,
            stores_by_address,
            picks: Default::default(),
        },
        entry,
    ))
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    let [shader] = shaders else { return false };
    shader.builder
}

/// Whether a container of `stage` is a program of the structure builder
/// (found once, when the container is first seen).
#[cfg(windows)]
fn of_builder_container(stage: &str, bytes: &[u8]) -> bool {
    use victory_shader::{Container, FourCC};
    if stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(bytes) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// `VICTORY_BVH_BUILDER=1`: the builder's stages may run at all.
#[cfg(windows)]
pub(crate) fn builder_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1"))
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    if !builder_allowed() {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// The name the title's build left in a shader's container (`CS_...`,
/// `PS_...`, `TL_PS_...`): the longest run of name characters that begins
/// with a stage's letters and an underscore. For the log: which programs
/// the pipelines left out are (those the driver's compiler crashes on are
/// known by their digests only).
fn named(container: &[u8]) -> Option<&str> {
    let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    container
        .split(|&b| !part(b))
        .filter(|run| run.len() >= 8)
        .filter(|run| {
            [&b"CS_"[..], b"PS_", b"VS_", b"MS_", b"AS_", b"TL_"].iter().any(|stage| run.windows(stage.len()).take(4).any(|w| w == *stage))
        })
        .max_by_key(|run| run.len())
        .and_then(|run| std::str::from_utf8(run).ok())
}

#[cfg(all(windows, feature = "diagnostics"))]
impl Shader {
    /// The name the title's build left in its container ([`named`]).
    pub(crate) fn name(&self) -> Option<&str> {
        self.name_kept()
    }
}

/// Diagnostics: `VICTORY_DISPATCH_VIEWS=<part>[,<part>..]`: compute programs
/// whose name holds one of the parts have the textures and buffers they
/// read and write through tables logged at their dispatches
/// (`draw.rs` `dispatch_views`): what the title's culling is given, say
/// (`DepthPyramid,BatchCull`).
#[cfg(windows)]
fn watched(container: &[u8]) -> Option<String> {
    static PARTS: OnceLock<Vec<String>> = OnceLock::new();
    let parts = PARTS.get_or_init(|| {
        std::env::var("VICTORY_DISPATCH_VIEWS")
            .map(|v| v.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect())
            .unwrap_or_default()
    });
    if parts.is_empty() {
        return None;
    }
    let name = named(container)?;
    parts.iter().any(|p| name.contains(p.as_str())).then(|| name.to_owned())
}

#[cfg(test)]
mod named_tests {
    #[test]
    fn a_shader_is_named_by_the_longest_name_in_its_container() {
        assert_eq!(super::named(b"\0\x01CS_Short_1\0..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped\0main"), Some("CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped"));
        assert_eq!(super::named(b"\0TL_PS_PBR_MATERIAL_12\0"), Some("TL_PS_PBR_MATERIAL_12"));
        assert_eq!(super::named(b"\0main\0DXBC\0nothing_here_at_all"), None);
    }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        let name = shader.name_kept().unwrap_or_default();
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.len(), hash = %shader.hash, name, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    if crate::device::refused::matching::on() {
        for s in shaders.iter().filter(|s| s.stage == "compute") {
            if let Some(bytes) = s.bytes() {
                crate::device::refused::matching::followed(&bytes);
            }
        }
    }
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    crate::device::refused::creation();
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    crate::device::refused::creation();
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types 25 to 29 (pixel shader options, depth
/// stencil options, graphics shader limits, tessellation parameters,
/// compute shader limits; data at +4) are stepped over instead of ending the
/// stream: hardware hints, except the depth stencil options' back face
/// stencil masks and references, not taken yet. None seen from the title
/// (no "subobject of unknown size" in our logs). 100 to 102 (depth stencil
/// 2, rasterizer 1 and 2) are not sized.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        25 => Some((40, None)),
        26 | 29 => Some((32, None)),
        27 => Some((64, None)),
        28 => Some((16, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    crate::device::refused::creation();
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

/// Writes a refused precompiled description's parts as `name` in the
/// folder `precompiled` of the pipeline cache (`VICTORY_PRECOMPILED_MATCH=1`,
/// `crate::device::refused::matching`): for each part its name in 8 bytes,
/// its length in 8, then its bytes.
#[cfg(windows)]
pub(crate) fn keep_precompiled(name: &str, parts: &[(&'static str, Vec<u8>)]) {
    let Some(dir) = library::folder().map(|d| d.join("precompiled")) else {
        return;
    };
    let mut file = Vec::new();
    for (part, bytes) in parts {
        let mut tag = [0u8; 8];
        tag[..part.len().min(8)].copy_from_slice(&part.as_bytes()[..part.len().min(8)]);
        file.extend_from_slice(&tag);
        file.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        file.extend_from_slice(bytes);
    }
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(name), file)) {
        tracing::warn!(%e, name, "a refused precompiled description could not be kept");
    }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod held;
#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) mod quad;

/// The second host pipeline of a title pipeline for draws under the
/// console's quad sample mask ([`quad`]): its pixel shader translated with the
/// mask's discard, made by a worker on first asking; what a draw gets now.
#[cfg(windows)]
pub(crate) fn quad_pipeline<'a>(this: This) -> quad::Variant<'a> {
    if this.is_null() {
        return quad::Variant::NoPixel;
    }
    let p: &'a Pipeline = pipeline(this);
    let Some(ps) = p.shaders.iter().find(|s| s.stage == "pixel") else {
        return quad::Variant::NoPixel;
    };
    let variant = p.host.quad(|| {
        let masked = quad_shader(ps)?;
        Some(p.shaders.iter().map(|s| if Arc::ptr_eq(s, ps) { masked.clone() } else { s.clone() }).collect())
    });
    match variant.map(make::quad_ready) {
        None | Some(Some(None)) => quad::Variant::Failed,
        Some(None) => quad::Variant::NotReady,
        Some(Some(Some(host))) => quad::Variant::Masked(host),
    }
}

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
    start_letting_go();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
    known::flush();
}

#[cfg(test)]
mod tests {
    /// The console's own subobjects (type then 4-byte aligned data, padded
    /// to 8) are stepped over instead of ending the stream.
    #[test]
    fn console_subobjects_have_sizes() {
        for (kind, size) in [(25, 40), (26, 32), (27, 64), (28, 16), (29, 32)] {
            assert_eq!(super::subobject(kind), Some((size, None)), "type {kind}");
        }
        assert_eq!(super::subobject(100), None);
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.bytes().unwrap().to_vec()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
