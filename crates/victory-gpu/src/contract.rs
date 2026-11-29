//! Switches for points of the console's API contract where our answer
//! differs from the console's and changing it would change what the title's
//! existing calls get: each OFF unless set, read once (a sampler, a resource
//! size or a state taken one way must not be taken another way later in the
//! same run, so none of them goes by `VICTORY_AB`).

use std::sync::OnceLock;

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// The console's PRESENT resource state is its own bit, 0x10_0000, where the
/// host's PRESENT is 0 (common) and 0x10_0000 a bit the host keeps for
/// itself. `VICTORY_STATE_PRESENT=1`: the bit is dropped from the states we
/// pass the host (what this returns is masked out); off, it is passed on as
/// before. No run of ours has had the host complain of it.
pub(crate) fn console_present() -> u32 {
    static BIT: OnceLock<u32> = OnceLock::new();
    *BIT.get_or_init(|| present_bit(on("VICTORY_STATE_PRESENT")))
}

/// The bit [`console_present`] masks out, switched on or not.
fn present_bit(on: bool) -> u32 {
    if on { 0x10_0000 } else { 0 }
}

/// `VICTORY_LAYOUT_MORE=1`: texture layout values with a bank rotation in
/// bits 12 to 15, and layout 2 (a reserved resource), are given a console
/// layout (`victory_formats::texture::layout_swizzle`); off, they are refused
/// as before and the first such value is said once, so a run tells whether
/// the title uses them.
pub(crate) fn layout_more(layout: u32) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let more = *ON.get_or_init(|| on("VICTORY_LAYOUT_MORE"));
    if !more && victory_formats::texture::layout_needs_more(layout) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(
                layout = format_args!("{layout:#x}"),
                "a texture layout value only VICTORY_LAYOUT_MORE=1 gives a layout (a bank rotation or a reserved resource): refused as before"
            );
        });
    }
    more
}

/// The console's sampler address modes 7 and 8 (mirror once, then border or
/// half border) have no host form. Heap and root signature samplers clamp
/// them; the shader translator's samplers in code (`StaticSampler::
/// from_words`, from the hardware's modes) mirror them once, and clamp the
/// half border (6) as the API path does. `VICTORY_SAMPLER_MIRROR_ONCE=1`:
/// the API path mirrors 7 and 8 once too, so both agree.
pub(crate) fn sampler_mirror_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on("VICTORY_SAMPLER_MIRROR_ONCE"))
}

/// `VICTORY_WRITE32_TIMESTAMPS=1`: the 32-bit bottom-of-pipe write honours
/// the timestamp flags as the 64-bit one does (1 the GPU timestamp, 2 the
/// system timestamp, their low halves); off, it stores the value argument
/// whatever the flags say, as before.
pub(crate) fn write32_timestamps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on("VICTORY_WRITE32_TIMESTAMPS"))
}

#[cfg(test)]
mod tests {
    /// With the switch, the console's PRESENT bit leaves a state and its
    /// other bits stay; without it, nothing more is masked than before.
    #[test]
    fn the_console_present_bit() {
        let pc = |state: u32, on: bool| state & 0x01ff_ffff & !super::present_bit(on);
        assert_eq!(pc(0x10_0000, true), 0);
        assert_eq!(pc(0x10_0000 | 0x80, true), 0x80);
        assert_eq!(pc(0x10_0000 | 0x80, false), 0x10_0080);
        assert_eq!(pc(0x40_0000 | 0x0200_0000, true), 0x40_0000);
    }
}
