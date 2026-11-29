//! A depth plane drawn from its twin before a use in the same list reads it
//! (`VICTORY_PLANE_NOW=1`, off unless set; diagnostics builds: also through
//! `VICTORY_AB`).
//!
//! A depth texture whose depth plane shaders write through a twin of their
//! own (`crate::resource::Twin::plane`) had the plane drawn back from the
//! twin only when the list closed (`HostList::twins_to_depth`): a later use
//! in the same list read the plane as the list had found it, a frame behind.
//! That is the tiled lighting's class depth, which rectangles are drawn
//! against with the depth test "equal": about once a frame in every run
//! ("times used before the pass" in the depth planes line), so the lighting
//! and material classes lag wherever pixels changed since the last frame.
//! With the switch the pass is recorded where the use is. It sets a
//! pipeline, a root signature, a heap, a depth target, a viewport and a
//! scissor of its own, so the list notes that the title's state was taken
//! (`HostList::take_title_state_lost`), and the draw being bound sets the
//! title's again (`crate::draw::State::replay`) and binds from the start.

use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;

/// Depth planes drawn from their twins right before a use read them
/// ([`on`]), since the start.
pub(crate) static PLANES_NOW: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// A test's choice for the lists it records on its own thread.
    pub(crate) static TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a depth plane is drawn from its twin before the use that reads
/// it (see the module).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST.with(|t| t.get()) {
        return on;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLANE_NOW") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLANE_NOW"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_unless_set() {
        // Read from the environment the way every run reads it.
        if std::env::var_os("VICTORY_PLANE_NOW").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!super::on());
        }
        super::TEST.with(|t| t.set(Some(true)));
        assert!(super::on());
        super::TEST.with(|t| t.set(None));
    }
}
