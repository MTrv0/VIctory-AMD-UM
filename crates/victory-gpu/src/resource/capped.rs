//! Diagnostics: the host copies alive that [`super::over_cap`] made without
//! the larger levels their views show (1,024 texels a side unless
//! `VICTORY_TEXTURE_MAX` says otherwise, 512 from 92 % of the card's budget,
//! 256 from 97 %), by the texture's size, and what they would add on the card
//! with those levels: a number to judge `VICTORY_TEXTURE_MAX=0` by, as the
//! card's memory is private commit on this driver, megabyte for megabyte.
//!
//! The bytes are the title's layout's sizes of the levels left out (the
//! host's are about the same); "whole" adds the levels no view showed either.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{ResourceDesc, footprint};

/// By size class (the larger side of level 0: up to 1,024, 2,048, 4,096,
/// more): copies alive, the bytes the levels their views show would add, the
/// bytes every level would add.
static ALIVE: Mutex<[[u64; 3]; 4]> = Mutex::new([[0; 3]; 4]);

/// The capped copies alive by serial: their class and the two byte counts.
static COPIES: std::sync::LazyLock<Mutex<HashMap<u64, (usize, u64, u64)>>> = std::sync::LazyLock::new(Mutex::default);

fn class(side: u64) -> usize {
    match side {
        0..=1024 => 0,
        1025..=2048 => 1,
        2049..=4096 => 2,
        _ => 3,
    }
}

/// The bytes of a texture of `desc` from level `from` on.
fn from_level(desc: &ResourceDesc, from: u32) -> u64 {
    footprint(&desc.from_level(from)).map_or(0, |f| f.size)
}

/// Host copy `serial` of a texture of `desc` was made from level `base`,
/// where without the cap it would have been made from `uncapped`.
pub(super) fn made(serial: u64, desc: &ResourceDesc, base: u32, uncapped: u32) {
    if base <= uncapped {
        return;
    }
    let has = from_level(desc, base);
    let shown = from_level(desc, uncapped).saturating_sub(has);
    let whole = from_level(desc, 0).saturating_sub(has);
    let class = class(desc.width.max(u64::from(desc.height)));
    add(class, [1, shown, whole], true);
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).insert(serial, (class, shown, whole));
}

/// Host copy `serial` went.
pub(super) fn gone(serial: u64) {
    let Some((class, shown, whole)) = COPIES.lock().unwrap_or_else(|e| e.into_inner()).remove(&serial) else {
        return;
    };
    add(class, [1, shown, whole], false);
}

fn add(class: usize, n: [u64; 3], up: bool) {
    let mut alive = ALIVE.lock().unwrap_or_else(|e| e.into_inner());
    for (to, n) in alive[class].iter_mut().zip(n) {
        *to = if up { *to + n } else { to.saturating_sub(n) };
    }
}

/// The line for the 5 s lines.
pub(crate) fn line() -> String {
    let alive = *ALIVE.lock().unwrap_or_else(|e| e.into_inner());
    line_text(&alive)
}

fn line_text(alive: &[[u64; 3]; 4]) -> String {
    let mb = |b: u64| b >> 20;
    let all = alive.iter().fold([0u64; 3], |s, c| [s[0] + c[0], s[1] + c[1], s[2] + c[2]]);
    format!(
        "streamed textures alive without the larger levels their views show, for the cap of 1,024 a side (VICTORY_TEXTURE_MAX; 512 \
         from 92 % of the card's budget, 256 from 97 %): {} copies, which with those levels would take {} MB more on the card ({} MB \
         with every level); by their size up to 1,024: {} ({} MB), 2,048: {} ({} MB), 4,096: {} ({} MB), more: {} ({} MB)",
        all[0],
        mb(all[1]),
        mb(all[2]),
        alive[0][0],
        mb(alive[0][1]),
        alive[1][0],
        mb(alive[1][1]),
        alive[2][0],
        mb(alive[2][1]),
        alive[3][0],
        mb(alive[3][1]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_by_class() {
        assert_eq!(class(512), 0);
        assert_eq!(class(1024), 0);
        assert_eq!(class(2048), 1);
        assert_eq!(class(4096), 2);
        assert_eq!(class(8192), 3);
    }

    #[test]
    fn the_line_sums_the_classes() {
        let mut alive = [[0u64; 3]; 4];
        alive[1] = [10, 30 << 20, 40 << 20];
        alive[2] = [2, 48 << 20, 64 << 20];
        let text = line_text(&alive);
        assert!(text.contains(": 12 copies, which with those levels would take 78 MB more on the card (104 MB with every level)"), "{text}");
        assert!(text.contains("2,048: 10 (30 MB), 4,096: 2 (48 MB), more: 0 (0 MB)"), "{text}");
    }
}
