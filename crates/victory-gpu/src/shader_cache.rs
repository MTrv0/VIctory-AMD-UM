//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator's
//! version ([`victory_shader::TRANSLATOR_VERSION`]) and by its settings.
//! A rebuild that leaves the version keeps every translation: the store
//! grows by the shaders a change made translate, not by a whole new set
//! each build (16 GB of sets of earlier builds had piled up when the key
//! was the translator's source). Entries go through `victory-pipeline`'s
//! content-addressed cache, which writes them atomically; an entry that
//! does not read back is translated again.
//!
//! Each entry also names the build of the translator that made it (the
//! BLAKE3 of its sources, `build.rs`). One of an earlier build is served
//! as it is, and counted; `victory shaders` ([`precompile`]) translates it
//! again, keeps the new one and says how many came out different (then
//! the version should have been bumped). `VICTORY_SHADER_FRESH=1` does the
//! same in a run; `VICTORY_SHADER_KEY=source` keys by the translator's
//! source as before (a separate set for each build).
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too, and [`FORMAT`] bumped.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The encoding of entries ([`encode`]), part of the key. 3: with the views
/// the code writes through ([`victory_shader::emit::Written`]), which entries
/// of 2 do not have (served as they are, they would read as writing nothing).
/// 4: with the places the code moves halves through
/// (`victory_shader::emit::HostShader::half_views`), without which a cached
/// translation would be bound with the title's float views.
const FORMAT: u32 = 4;

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, StaticSampler, UserData, Written};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
/// The folder of [`CACHE`].
static FOLDER: OnceLock<PathBuf> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Hits on entries an earlier build of the translator made (served as they
/// are, or when refreshing translated again); of those translated again,
/// how many came out different.
static STALE: AtomicU64 = AtomicU64::new(0);
static REFRESHED: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicU64 = AtomicU64::new(0);

/// The build of the translator (the BLAKE3 of its sources, `build.rs`).
const SOURCE: &str = env!("VICTORY_TRANSLATOR");

/// How cached translations are keyed (`VICTORY_SHADER_KEY`).
fn keyed_by_source() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SHADER_KEY").is_ok_and(|v| v == "source"))
}

/// Whether a run translates entries of an earlier build again
/// (`VICTORY_SHADER_FRESH=1`; [`precompile`] always does).
fn refresh_in_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_FRESH").is_some_and(|v| v == "1"))
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir.clone()) {
        Ok(cache) => {
            if CACHE.set(cache).is_ok() {
                let _ = FOLDER.set(dir);
            }
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// The shader cache's folder, if there is one.
pub(crate) fn folder() -> Option<&'static std::path::Path> {
    FOLDER.get().map(PathBuf::as_path)
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Since the start: entries of an earlier build of the translator met,
/// those of them translated again, and those that came out different.
pub fn stale_counts() -> (u64, u64, u64) {
    (STALE.load(Ordering::Relaxed), REFRESHED.load(Ordering::Relaxed), CHANGED.load(Ordering::Relaxed))
}

/// What identifies a translation beside its container: the translator's
/// version (or with `VICTORY_SHADER_KEY=source` its sources), the form of
/// entries, the settings it runs with, and what it was told of the host.
/// Not our executable: a rebuild of anything else used to translate every
/// shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = if keyed_by_source() {
            SOURCE.as_bytes().to_vec()
        } else {
            format!("version {}", victory_shader::TRANSLATOR_VERSION).into_bytes()
        };
        bytes.extend_from_slice(&FORMAT.to_le_bytes());
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            "VICTORY_LDS_FLAGS",
            "VICTORY_F16_NEAREST",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_NO_DISCARD",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // So is a pixel program's killed lanes leaving at the kill
        // (`VICTORY_LIVE_QUADS=0`): only while it is set so, so that the
        // translations cached without it are still served without it.
        if !victory_shader::structure::live_quads() {
            tracing::info!("VICTORY_LIVE_QUADS=0: a pixel program's killed lanes leave at the kill, as before translator version 6");
            bytes.extend_from_slice(b"VICTORY_LIVE_QUADS=0\0");
        }
        // So is 16-bit typed accesses through table places going by way of
        // 32-bit floats (`VICTORY_HALF_VIEWS=0`): only while it is set so,
        // so that the translations cached without it are still served
        // without it.
        if !victory_shader::emit::half_views() {
            tracing::info!(
                "VICTORY_HALF_VIEWS=0: 16-bit typed accesses through table views go by way of 32-bit floats, as before translator version 7"
            );
            bytes.extend_from_slice(b"VICTORY_HALF_VIEWS=0\0");
        }
        // So is the group counter for console lanes in groups of several host
        // waves (`VICTORY_THREAD_TICKET=1`): only while it is on, so that the
        // translations cached without it are still served without it.
        if std::env::var_os("VICTORY_THREAD_TICKET").is_some_and(|v| v == "1") {
            tracing::info!("VICTORY_THREAD_TICKET=1: console lanes in groups of several host waves take their threads from a group counter");
            bytes.extend_from_slice(b"VICTORY_THREAD_TICKET=1");
            bytes.push(0);
        }
        // So is whether pixel programs keep the console's early depth test
        // (`VICTORY_EARLY_DEPTH=1`): only while it is on, so that the
        // translations cached without it are still served without it.
        if victory_shader::emit::early_depth() {
            tracing::info!(
                "VICTORY_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
            bytes.extend_from_slice(b"VICTORY_EARLY_DEPTH=1");
            bytes.push(0);
        }
        // So are the f32 denormal mode a translation declares
        // (`VICTORY_F32_DENORM=ftz|preserve`) and compute samples taking
        // gradients from the quad of lanes (`VICTORY_CS_DERIVATIVES=1`): only
        // while set, so that the translations cached without them are still
        // served without them.
        if let Some(mode) = victory_shader::emit::f32_denorm() {
            tracing::info!(mode, "VICTORY_F32_DENORM: translations declare this f32 denormal mode");
            bytes.extend_from_slice(b"VICTORY_F32_DENORM=");
            bytes.extend_from_slice(mode.as_bytes());
            bytes.push(0);
        }
        if victory_shader::emit::cs_derivatives() {
            tracing::info!(
                "VICTORY_CS_DERIVATIVES=1: compute samples with an implicit level take gradients from each quad of lanes"
            );
            bytes.extend_from_slice(b"VICTORY_CS_DERIVATIVES=1\0");
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // Renderer port 5 (`VICTORY_PORT_CBV=1`): constant buffers read as raw
        // bytes. Only when on, so the translations cached without it keep
        // their key.
        if victory_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"VICTORY_PORT_CBV=1");
        }
        // Ray-tracing node tests that answer no hit (`VICTORY_BVH_NO_HIT=1`)
        // or miss every node (`VICTORY_BVH_MISS=1`), both off by default and
        // never on with `VICTORY_BVH_BUILDER=1`: only while on, so that the
        // translations cached without them keep their key
        // (VIctory-NVIDIA ac24e23, 0721b91).
        if victory_shader::emit::bvh_no_hit() {
            tracing::info!("VICTORY_BVH_NO_HIT=1: ray-tracing node tests answer no hit and read nothing");
            bytes.extend_from_slice(b"VICTORY_BVH_NO_HIT=1\0");
        }
        if victory_shader::emit::bvh_miss() {
            tracing::info!("VICTORY_BVH_MISS=1: ray-tracing node tests miss every node");
            bytes.extend_from_slice(b"VICTORY_BVH_MISS=1\0");
        }
        // Quad reads in divergent pixel code guarded by a ballot
        // (`VICTORY_QUAD_GUARD=1`, off by default): only while on, so that
        // the translations cached without it keep their key.
        if victory_shader::emit::quad_guard() {
            tracing::info!(
                "VICTORY_QUAD_GUARD=1: quad reads in divergent pixel code take the lane's own value where the lane they read is not running"
            );
            bytes.extend_from_slice(b"VICTORY_QUAD_GUARD=1\0");
        }
        // Ordered 64-bit integer compares by their dwords
        // (`VICTORY_CMP64_DWORDS=1`, off by default): only while on, so that
        // the translations cached without it keep their key.
        if victory_shader::emit::cmp64_dwords() {
            tracing::info!("VICTORY_CMP64_DWORDS=1: ordered 64-bit integer compares go by their two dwords");
            bytes.extend_from_slice(b"VICTORY_CMP64_DWORDS=1\0");
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    let translate = |c: &[u8]| victory_shader::emit::translate(c).map_err(|e| e.to_string());
    match CACHE.get() {
        Some(cache) => cached(cache, &build(), container, translate, true)?,
        None => translate(container)?,
    };
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// `VICTORY_NO_VIGNETTE=1`: strips the title's inline `ApplyVignette` block in
/// the 13 `PS_Composite*` / `PS_LateComposite` pixel shaders, keyed only for
/// those containers so all other cached shaders and pipelines stay untouched.
fn no_vignette() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_NO_VIGNETTE").is_some_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_NO_VIGNETTE=1: PostFX composite vignette disabled");
        }
        on
    })
}

/// `VICTORY_NO_SCREEN_OVERLAY=1`: leaves out the whole-screen texture the
/// PostFX composite blends over the picture
/// (`victory_shader::emit::is_postfx_overlay_container`; an experiment
/// against a dark band at the top of the screen), keyed only for those
/// containers as [`no_vignette`].
fn no_overlay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_NO_SCREEN_OVERLAY").is_some_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_NO_SCREEN_OVERLAY=1: PostFX composite screen overlay left out");
        }
        on
    })
}

/// Which PostFX strips apply to `container` (vignette, overlay); `None` for
/// none. With the vignette alone the cache key is the one it always was.
fn postfx_strips(container: &[u8]) -> Option<(bool, bool, &'static [u8])> {
    let vignette = no_vignette() && victory_shader::emit::is_postfx_vignette_container(container);
    let overlay = no_overlay() && victory_shader::emit::is_postfx_overlay_container(container);
    postfx_mark(vignette, overlay).map(|mark| (vignette, overlay, mark))
}

/// The mark of [`postfx_strips`]' key ([`postfx_key`]); `None` for neither.
fn postfx_mark(vignette: bool, overlay: bool) -> Option<&'static [u8]> {
    match (vignette, overlay) {
        (false, false) => None,
        (true, false) => Some(b"postfx no vignette 1"),
        (false, true) => Some(b"postfx no overlay 1"),
        (true, true) => Some(b"postfx no vignette 1 no overlay 1"),
    }
}

/// The cache key of a PostFX strip: `build`, then for the quad sample
/// mask's translation its mark, then `mark`.
fn postfx_key(build: &[u8; 32], quad_masked: bool, mark: &[u8]) -> [u8; 32] {
    let mut key = blake3::Hasher::new();
    key.update(build);
    if quad_masked {
        key.update(b"quad sample mask 1 ");
    }
    key.update(mark);
    *key.finalize().as_bytes()
}

/// The translation of a console shader container, from the cache when
/// there is one, and the cache entry it was read from (none when it was not
/// cached).
pub(crate) fn host_shader(container: &[u8]) -> Result<(HostShader, Option<PathBuf>), String> {
    if let Some(shader) = zero_mip_loads(container) {
        return shader.map(|s| (s, None));
    }
    if let Some((vignette, overlay, mark)) = postfx_strips(container) {
        let translate = |c: &[u8]| {
            victory_shader::emit::with_postfx_strips(vignette, overlay, || victory_shader::emit::translate(c)).map_err(|e| e.to_string())
        };
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if overlay && SAID.fetch_add(1, Ordering::Relaxed) < 13 {
            tracing::info!("VICTORY_NO_SCREEN_OVERLAY=1: a PostFX composite translated without its screen overlay");
        }
        return match CACHE.get() {
            Some(cache) => {
                cached_at(cache, &postfx_key(&build(), false, mark), SOURCE, container, translate, refresh_in_runs())
            }
            None => translate(container).map(|s| (s, None)),
        };
    }
    let translate = |c: &[u8]| victory_shader::emit::translate(c).map_err(|e| e.to_string());
    match CACHE.get() {
        Some(cache) => cached_at(cache, &build(), SOURCE, container, translate, refresh_in_runs()),
        None => translate(container).map(|s| (s, None)),
    }
}

/// A diagnostic (`VICTORY_ZERO_MIP_LOADS=<hash>,...`, the 16 hex digits the
/// logs name a shader by): a program named reads zeros from every level it
/// loads (the title's culling programs: nothing in front of anything in
/// their depth pyramid). Translated anew each run and never cached, so the
/// cache holds no such translation and needs no key for it. None for a
/// program not named, or with the switch unset.
fn zero_mip_loads(container: &[u8]) -> Option<Result<HostShader, String>> {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| zero_mip_names(std::env::var("VICTORY_ZERO_MIP_LOADS").ok().as_deref()));
    if names.is_empty() {
        return None;
    }
    let hash = blake3::hash(container).to_hex()[..16].to_owned();
    if !names.contains(&hash) {
        return None;
    }
    tracing::warn!(hash, "VICTORY_ZERO_MIP_LOADS: this program's level reads give zeros");
    Some(victory_shader::emit::with_zero_mip_loads(|| {
        victory_shader::emit::translate(container).map_err(|e| e.to_string())
    }))
}

/// The hashes `VICTORY_ZERO_MIP_LOADS` names, lower case. Pure, for testing.
fn zero_mip_names(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split(',')
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect()
}

/// [`host_shader`] for the console's quad sample mask
/// (`victory_shader::emit::translate_quad_masked`, `crate::pipeline::quad`):
/// cached under a key of its own ([`build`] and a mark), so the plain
/// translation's entry of the same container stays as it is.
#[cfg(windows)]
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<(HostShader, Option<PathBuf>), String> {
    if let Some((vignette, overlay, mark)) = postfx_strips(container) {
        let translate = |c: &[u8]| {
            victory_shader::emit::with_postfx_strips(vignette, overlay, || victory_shader::emit::translate_quad_masked(c))
                .map_err(|e| e.to_string())
        };
        return match CACHE.get() {
            Some(cache) => {
                cached_at(cache, &postfx_key(&build(), true, mark), SOURCE, container, translate, refresh_in_runs())
            }
            None => translate(container).map(|s| (s, None)),
        };
    }
    let translate = |c: &[u8]| victory_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    match CACHE.get() {
        Some(cache) => {
            let mut key = blake3::Hasher::new();
            key.update(&build());
            key.update(b"quad sample mask 1");
            cached_at(cache, key.finalize().as_bytes(), SOURCE, container, translate, refresh_in_runs())
        }
        None => translate(container).map(|s| (s, None)),
    }
}

/// [`host_shader`] for a program whose typed table views `bindings` hold
/// 16-bit unsigned integers (`victory_shader::emit::translate_table_uint16`,
/// `crate::pipeline::host::FORMULA_TABLE`): cached under a key of its own
/// ([`build`], a mark and the views), so the plain translation's entry of the
/// same container stays as it is.
#[cfg(windows)]
pub(crate) fn host_shader_table_uint16(
    container: &[u8],
    bindings: &'static [victory_shader::emit::TableUint16],
) -> Result<HostShader, String> {
    let translate =
        |c: &[u8]| victory_shader::emit::translate_table_uint16(c, bindings).map_err(|e| e.to_string());
    match CACHE.get() {
        Some(cache) => {
            let mut key = blake3::Hasher::new();
            key.update(&build());
            key.update(b"table uint16 views 1");
            for b in bindings {
                key.update(&[b.slot, b.components]);
                key.update(&b.offset_dwords.to_le_bytes());
            }
            cached_at(cache, key.finalize().as_bytes(), SOURCE, container, translate, refresh_in_runs())
                .map(|(s, _)| s)
        }
        None => translate(container),
    }
}

/// The host code of the cache entry at `path` (one [`host_shader`] named),
/// read as every entry is ([`read_entry`]); `None` if it is gone or does
/// not read. The caller checks it is the code it had.
pub(crate) fn entry_dxil(path: &std::path::Path) -> Option<Vec<u8>> {
    read_entry(path).map(|(shader, _)| shader.dxil)
}

/// A cache entry: the shader and the build of the translator that made it.
fn read_entry(path: &std::path::Path) -> Option<(HostShader, Vec<u8>)> {
    std::fs::read(path).ok().and_then(|b| decode(&b))
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<'a, F> {
    translate: F,
    /// The build of the translator, written into the entry.
    source: &'a str,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<'_, F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader, self.source))
    }
}

/// `refresh`: an entry an earlier build of the translator made is
/// translated again (and replaced) rather than served.
fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<HostShader, String> {
    cached_by(cache, build, SOURCE, container, translate, refresh)
}

/// [`cached`] with the build of the translator given (`source`).
fn cached_by(
    cache: &Cache,
    build: &[u8; 32],
    source: &str,
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<HostShader, String> {
    cached_at(cache, build, source, container, translate, refresh).map(|(shader, _)| shader)
}

/// [`cached_by`], and the entry the shader was read from (none if it was
/// translated without one, every try at the entry having failed).
fn cached_at(
    cache: &Cache,
    build: &[u8; 32],
    source: &str,
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    refresh: bool,
) -> Result<(HostShader, Option<PathBuf>), String> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        source,
        ran: AtomicBool::new(false),
    };
    let mut old: Option<HostShader> = None;
    for _ in 0..3 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        if let Some((shader, made_by)) = read_entry(&path) {
            let ran = converter.ran.load(Ordering::Relaxed);
            if !ran && made_by != source.as_bytes() {
                STALE.fetch_add(1, Ordering::Relaxed);
                if refresh && old.is_none() {
                    // Translated again in its place; what came out before
                    // is what the new one is compared with.
                    tracing::debug!(path = %path.display(), "shader cache entry of an earlier translator; translating again");
                    old = Some(shader);
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::info!("shader translations of an earlier build of the translator (same version) are served; `victory shaders` translates them again");
                }
            }
            if let Some(old) = old.take() {
                REFRESHED.fetch_add(1, Ordering::Relaxed);
                if old != shader {
                    CHANGED.fetch_add(1, Ordering::Relaxed);
                }
            }
            let (counter, what) = if ran {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok((shader, Some(path)));
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container).map(|shader| (shader, None))
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists, after the build of the
/// translator that made the entry (`source`, length-prefixed).
fn encode(s: &HostShader, source: &str) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    word(&mut out, source.len() as u32);
    out.extend(source.as_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    let w = &s.written;
    word(&mut out, u32::from(w.any));
    for slots in [&w.root_uavs, &w.tables] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, w.table_views.len() as u32);
    for &(slot, descriptor) in &w.table_views {
        word(&mut out, u32::from(slot));
        word(&mut out, descriptor);
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    out
}

/// The shader and the build of the translator that made it.
fn decode(bytes: &[u8]) -> Option<(HostShader, Vec<u8>)> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let made_by = r.list()?;
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let any = match r.word()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let root_uavs_written = r.list()?;
    let tables = r.list()?;
    let n = r.word()? as usize;
    let mut table_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        table_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let written = Written {
        any,
        root_uavs: root_uavs_written,
        tables,
        table_views,
    };
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some((
        HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        written,
        half_views,
        },
        made_by,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PostFX strips' keys, of the plain translation and of the quad
    /// sample mask's: with neither switch there is no strip key (the plain
    /// keys, which this does not touch); with the vignette alone the keys are
    /// byte for byte those made before the screen overlay's switch (one
    /// update of the whole mark, as they were made); the overlay's, alone
    /// or with the vignette, are keys of their own, apart from each other
    /// and from every plain key.
    #[test]
    fn the_postfx_keys_keep_the_vignettes_and_part_the_overlays() {
        let build = *blake3::hash(b"a translator build").as_bytes();
        fn once(parts: &[&[u8]]) -> [u8; 32] {
            let mut key = blake3::Hasher::new();
            for part in parts {
                key.update(part);
            }
            *key.finalize().as_bytes()
        }
        assert_eq!(postfx_mark(false, false), None);
        let vignette = postfx_mark(true, false).unwrap();
        assert_eq!(postfx_key(&build, false, vignette), once(&[&build, b"postfx no vignette 1"]));
        assert_eq!(postfx_key(&build, true, vignette), once(&[&build, b"quad sample mask 1 postfx no vignette 1"]));
        let plain = [build, once(&[&build, b"quad sample mask 1"])];
        let mut keys = plain.to_vec();
        for (v, o) in [(true, false), (false, true), (true, true)] {
            let mark = postfx_mark(v, o).unwrap();
            keys.extend([postfx_key(&build, false, mark), postfx_key(&build, true, mark)]);
        }
        let mut apart = keys.clone();
        apart.sort();
        apart.dedup();
        assert_eq!(apart.len(), keys.len(), "every key its own");
    }

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            written: Written {
                any: false,
                root_uavs: vec![1, 253],
                tables: vec![4],
                table_views: vec![(2, 0), (2, 7)],
            },
            half_views: vec![(0, 8), (4, 0)],
        }
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH2 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate, false), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail, false).is_err());
    }

    /// The entry a translation came from gives its host code back
    /// (`pipeline::held`), and nothing once it is gone or damaged.
    #[test]
    fn entries_give_their_host_code_back() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let translate = |_: &[u8]| Ok(shader());
        let (first, entry) = cached_at(&cache, &[3; 32], SOURCE, b"held container", translate, false).unwrap();
        let entry = entry.expect("translated into an entry");
        assert_eq!(entry_dxil(&entry), Some(first.dxil.clone()));
        // A hit names the same entry.
        let (_, again) = cached_at(&cache, &[3; 32], SOURCE, b"held container", translate, false).unwrap();
        assert_eq!(again.as_deref(), Some(entry.as_path()));
        std::fs::write(&entry, b"VSH2 broken").unwrap();
        assert_eq!(entry_dxil(&entry), None);
        std::fs::remove_file(&entry).unwrap();
        assert_eq!(entry_dxil(&entry), None);
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader(), "made by");
        assert_eq!(decode(&bytes), Some((shader(), b"made by".to_vec())));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
        // Entries of the encoding before the translator's build was in them.
        let mut v1 = bytes.clone();
        v1[3] = b'1';
        assert_eq!(decode(&v1), None);
    }

    /// An entry an earlier build of the translator made, under the same
    /// version: served as it is; when refreshing translated again in its
    /// place, and a different result counted.
    #[test]
    fn entries_of_an_earlier_translator_are_served_or_refreshed() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [9u8; 32];
        let container = b"a container of an earlier build".as_slice();
        let runs = AtomicU64::new(0);
        let old = || {
            let mut s = shader();
            s.dxil = b"the old translation".to_vec();
            s
        };
        let first = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(old())
        };
        assert_eq!(cached_by(&cache, &build, "build a", container, first, false), Ok(old()));
        let now = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        let (stale, refreshed, changed) = stale_counts();
        // The next build, same version: the old translation, not translated.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, false), Ok(old()));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        // Refreshing: translated again and kept.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, true), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        // Now the entry is this build's: served when refreshing too.
        assert_eq!(cached_by(&cache, &build, "build b", container, now, true), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        // (Other tests count too; these at least.)
        let (s, r, c) = stale_counts();
        assert!(s >= stale + 2 && r > refreshed && c > changed, "{s} {r} {c}");
    }

    /// `VICTORY_BVH_NO_HIT=1` and `VICTORY_BVH_MISS=1` each give translations a key of their
    /// own, so they never meet those of the full walk; off, set to 0, or blocked by
    /// `VICTORY_BVH_BUILDER=1` they leave the default key, so the caches made without them
    /// stay (VIctory-NVIDIA ac24e23). The key is read once a process, so each setting is
    /// a child run of this test.
    #[test]
    fn bvh_no_hit_changes_the_shader_cache_key() {
        const CHILD: &str = "VICTORY_CACHE_BVH_NO_HIT_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("\nbvh-cache-key={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let key = |vars: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "shader_cache::tests::bvh_no_hit_changes_the_shader_cache_key",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("VICTORY_BVH_NO_HIT")
            .env_remove("VICTORY_BVH_MISS")
            .env_remove("VICTORY_BVH_BUILDER")
            .env_remove("VICTORY_QUAD_GUARD");
            for &(name, value) in vars {
                cmd.env(name, value);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("bvh-cache-key=").map(|(_, k)| k.to_owned()))
                .expect("child printed its cache key")
        };
        let (no_hit, miss, builder) = ("VICTORY_BVH_NO_HIT", "VICTORY_BVH_MISS", "VICTORY_BVH_BUILDER");
        let default_key = key(&[]);
        assert_eq!(default_key, key(&[(no_hit, "0")]), "default is off and matches VICTORY_BVH_NO_HIT=0");
        assert_eq!(default_key, key(&[(miss, "0")]), "default is off and matches VICTORY_BVH_MISS=0");
        assert_eq!(default_key, key(&[(builder, "1")]), "default shares key with VICTORY_BVH_BUILDER=1");
        assert_eq!(
            default_key,
            key(&[(no_hit, "1"), (miss, "1"), (builder, "1")]),
            "VICTORY_BVH_BUILDER=1 turns both off"
        );
        let no_hit_on = key(&[(no_hit, "1")]);
        assert_eq!(no_hit_on, key(&[(no_hit, "1"), (builder, "0")]), "opt-in no-hit shares one key");
        assert_ne!(default_key, no_hit_on, "VICTORY_BVH_NO_HIT=1 must use a key of its own");
        let miss_on = key(&[(miss, "1")]);
        assert_ne!(default_key, miss_on, "VICTORY_BVH_MISS=1 must use a key of its own");
        assert_ne!(no_hit_on, miss_on, "the two give different translations");
        // The quad guard the same way: off by default, a key of its own when on.
        let guard = "VICTORY_QUAD_GUARD";
        assert_eq!(default_key, key(&[(guard, "0")]), "default is off and matches VICTORY_QUAD_GUARD=0");
        let guard_on = key(&[(guard, "1")]);
        assert_ne!(default_key, guard_on, "VICTORY_QUAD_GUARD=1 must use a key of its own");
    }
}

#[cfg(test)]
mod switch_key_tests {
    use super::*;

    /// `VICTORY_F32_DENORM` (`ftz`, `preserve`) and `VICTORY_CS_DERIVATIVES=1`
    /// each give translations a key of their own; unset, or set to a value
    /// they do not take, they leave the default key, so the caches made
    /// without them stay. The key is read once a process, so each setting is
    /// a child run of this test.
    #[test]
    fn denormals_and_compute_gradients_key_the_cache_only_while_set() {
        const CHILD: &str = "VICTORY_CACHE_DENORM_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("\ndenorm-cache-key={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let key = |vars: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "shader_cache::switch_key_tests::denormals_and_compute_gradients_key_the_cache_only_while_set",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("VICTORY_SHADER_KEY")
            .env_remove("VICTORY_F32_DENORM")
            .env_remove("VICTORY_CS_DERIVATIVES");
            for &(name, value) in vars {
                cmd.env(name, value);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("denorm-cache-key=").map(|(_, k)| k.to_owned()))
                .expect("child printed its cache key")
        };
        let (denorm, gradients) = ("VICTORY_F32_DENORM", "VICTORY_CS_DERIVATIVES");
        let default_key = key(&[]);
        assert_eq!(default_key, key(&[(denorm, "any")]), "a mode it does not take is the default");
        assert_eq!(default_key, key(&[(gradients, "0")]), "VICTORY_CS_DERIVATIVES=0 is the default");
        let ftz = key(&[(denorm, "ftz")]);
        let preserve = key(&[(denorm, "preserve")]);
        let quads = key(&[(gradients, "1")]);
        assert_ne!(default_key, ftz);
        assert_ne!(default_key, preserve);
        assert_ne!(ftz, preserve);
        assert_ne!(default_key, quads);
    }

    /// `VICTORY_CMP64_DWORDS=1` gives translations a key of its own; unset or
    /// set otherwise it leaves the key as it was before the switch, so no
    /// cached translation is made again. A child run per setting, as above.
    #[test]
    fn dword_compares_key_the_cache_only_while_on() {
        const CHILD: &str = "VICTORY_CACHE_CMP64_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("\ncmp64-cache-key={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let key = |value: Option<&str>| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "shader_cache::switch_key_tests::dword_compares_key_the_cache_only_while_on",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("VICTORY_SHADER_KEY")
            .env_remove("VICTORY_CMP64_DWORDS");
            if let Some(value) = value {
                cmd.env("VICTORY_CMP64_DWORDS", value);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("cmp64-cache-key=").map(|(_, k)| k.to_owned()))
                .expect("child printed its cache key")
        };
        let default_key = key(None);
        assert_eq!(default_key, key(Some("0")), "VICTORY_CMP64_DWORDS=0 is the default");
        assert_eq!(default_key, key(Some("")), "an empty value is the default");
        assert_ne!(default_key, key(Some("1")), "VICTORY_CMP64_DWORDS=1 must use a key of its own");
    }

    #[test]
    fn zero_mip_loads_names_hashes_by_their_lower_case_digits() {
        assert!(zero_mip_names(None).is_empty());
        assert!(zero_mip_names(Some(" , ")).is_empty());
        assert_eq!(
            zero_mip_names(Some("731A39171B568298, 0123456789abcdef,")),
            ["731a39171b568298", "0123456789abcdef"]
        );
    }
}
