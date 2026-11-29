//! The parts of a range declared written that no earlier declared range
//! holds ([`super::Shadow::writing`]), found by one sweep over the earlier
//! ranges instead of cutting the parts by each in turn
//! (`VICTORY_SNAP_SWEEP=1`; off by default).
//!
//! Why: the parts were cut by every range pending for the copy, one after
//! the other, a new list of parts each time: for a copy with thousands of
//! ranges declared in a frame that is quadratic, on the recording threads
//! and the submitting one. Here the ranges that meet it are gathered, sorted
//! once and walked ([`super::outside`]).
//!
//! What is the same: the parts. The cuts of the old way leave exactly the
//! bytes of the range outside every pending range, in order, as separate
//! parts where pending ranges leave gaps; [`super::outside`] gives the same.
//! A pending range of no bytes cuts a part in two in the old way without
//! taking a byte: such a batch is left to the old way, as are small ones.
//! The tests below compare the two.

use super::outside;

/// Whether the parts are found by the sweep (`VICTORY_SNAP_SWEEP=1`; off by
/// default; `VICTORY_AB` can name it).
pub(super) fn on() -> bool {
    crate::asked_on!("VICTORY_SNAP_SWEEP")
}

/// The parts of `range` that none of `pending` (each seen through `inside`)
/// holds, cutting by each in turn: the old way, and the reference.
pub(super) fn parts_pairwise(
    range: (usize, usize),
    pending: &[(usize, usize)],
    inside: impl Fn((usize, usize)) -> (usize, usize),
) -> Vec<(usize, usize)> {
    let mut parts = vec![range];
    for &span in pending {
        let (a, e) = inside(span);
        let mut rest = Vec::with_capacity(parts.len() + 1);
        for (from, to) in parts {
            if e <= from || a >= to {
                rest.push((from, to));
                continue;
            }
            if from < a {
                rest.push((from, a));
            }
            if e < to {
                rest.push((e, to));
            }
        }
        parts = rest;
    }
    parts
}

/// [`parts_pairwise`] by one sweep, for 32 pending ranges or more; the same
/// parts.
pub(super) fn parts(
    range: (usize, usize),
    pending: &[(usize, usize)],
    inside: impl Fn((usize, usize)) -> (usize, usize),
) -> Vec<(usize, usize)> {
    let (from, to) = range;
    if pending.len() < 32 || from >= to {
        return parts_pairwise(range, pending, inside);
    }
    let mut skip = Vec::new();
    for &span in pending {
        let (a, b) = inside(span);
        if b <= from || a >= to {
            continue;
        }
        if a >= b {
            return parts_pairwise(range, pending, inside);
        }
        if a <= from && b >= to {
            return Vec::new();
        }
        skip.push((a, b));
    }
    outside(from, to, skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sweep_matches_pairwise() {
        let mut seed = 123_456_789u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize
        };
        for count in [0, 1, 31, 32, 33, 128, 1024, 2800] {
            for _ in 0..32 {
                let pending: Vec<_> = (0..count)
                    .map(|_| {
                        let a = next() % 32768;
                        (a, a + 1 + next() % 256)
                    })
                    .collect();
                let inside = |(a, b): (usize, usize)| (a.clamp(32, 32700), b.clamp(32, 32700));
                let a = next() % 16000;
                let b = a + 1 + next() % 16000;
                let range = inside((a, b));
                assert_eq!(parts(range, &pending, inside), parts_pairwise(range, &pending, inside), "{count} pending");
            }
        }
        let identity = |r| r;
        let mut pending: Vec<_> = (0..2800).map(|i| (i * 8 + 2, i * 8 + 4)).collect();
        for range in [(0, 22400), (8, 16), (9, 9), (50000, 60000)] {
            assert_eq!(parts(range, &pending, identity), parts_pairwise(range, &pending, identity));
        }
        pending.push((5, 5));
        assert_eq!(parts((0, 22400), &pending, identity), parts_pairwise((0, 22400), &pending, identity));
        pending.push((0, 22400));
        assert!(parts((0, 22400), &pending, identity).is_empty());
    }

    /// Off unless asked for.
    #[test]
    fn the_sweep_is_off_unless_asked_for() {
        if std::env::var_os("VICTORY_SNAP_SWEEP").is_some() || std::env::var_os("VICTORY_AB").is_some() {
            return;
        }
        assert!(!on());
    }
}
