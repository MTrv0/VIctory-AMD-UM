//! The levels of the steps done on the card ([`super::plan`]) found by an
//! index of the address ranges read and written so far, instead of each step
//! against every earlier one (`VICTORY_PLAN_INDEXED=1`; off by default).
//!
//! Why: the pairwise way ([`super::pairwise_levels`]) puts each copy against
//! every step before it and each fill against every copy before it, which for
//! the 2,800 fills and some copies a frame of the opening's big submission is
//! millions of comparisons on the submitting thread. Here the ends of all the
//! ranges are sorted once, and two range-maximum trees over the pieces
//! between them say, for a step, the highest level of an earlier write (and,
//! for a copy, of an earlier read) that meets what it reads or writes.
//!
//! What is the same: every level. A step is put behind exactly the steps the
//! pairwise way puts it behind (a range meets another iff they share one of
//! the pieces between sorted ends), and the trees are asked before the step
//! itself goes into them, as the pairwise way looks only at earlier steps.
//! Ranges of no bytes, for which the pairwise test has a meaning of its own,
//! are left to the pairwise way, and so are small batches. The tests below
//! compare the two on random batches.

use super::{Does, pairwise_levels, reads_writes};

/// Whether the plan finds the levels by the index (`VICTORY_PLAN_INDEXED=1`;
/// off by default; `VICTORY_AB` can name it).
pub(super) fn indexed() -> bool {
    crate::asked_on!("VICTORY_PLAN_INDEXED")
}

/// A range maximum over pieces of the address space: each cell stands for
/// the bytes between two neighbouring ends. An earlier step records its
/// level plus one, so 0 means nothing there. A raise that covers a whole
/// node is kept in that node's tag.
struct LevelIndex {
    size: usize,
    max: Vec<u32>,
    tag: Vec<u32>,
}

impl LevelIndex {
    fn new(cells: usize) -> Self {
        let size = cells.max(1).next_power_of_two();
        Self {
            size,
            max: vec![0; 2 * size],
            tag: vec![0; 2 * size],
        }
    }

    fn raise(&mut self, from: usize, to: usize, value: u32) {
        self.raise_at(1, 0, self.size, from, to, value);
    }

    fn raise_at(&mut self, node: usize, lo: usize, hi: usize, from: usize, to: usize, value: u32) {
        if to <= lo || hi <= from {
            return;
        }
        self.max[node] = self.max[node].max(value);
        if from <= lo && hi <= to {
            self.tag[node] = self.tag[node].max(value);
            return;
        }
        let mid = (lo + hi) / 2;
        self.raise_at(node * 2, lo, mid, from, to, value);
        self.raise_at(node * 2 + 1, mid, hi, from, to, value);
    }

    fn query(&self, from: usize, to: usize) -> u32 {
        self.query_at(1, 0, self.size, from, to)
    }

    fn query_at(&self, node: usize, lo: usize, hi: usize, from: usize, to: usize) -> u32 {
        if to <= lo || hi <= from {
            return 0;
        }
        if from <= lo && hi <= to {
            return self.max[node];
        }
        let mid = (lo + hi) / 2;
        self.tag[node]
            .max(self.query_at(node * 2, lo, mid, from, to))
            .max(self.query_at(node * 2 + 1, mid, hi, from, to))
    }
}

/// The levels by the index: earlier reads and writes kept apart. A fill
/// stands behind the writes it meets; a copy also behind the earlier reads
/// of its destination. `None` where a step is not a copy or a fill, or has a
/// range of no bytes (left to the pairwise way).
fn indexed_levels(does: &[Does], order: &[usize]) -> Option<Vec<(usize, u32)>> {
    let mut ends = Vec::with_capacity(order.len() * 4);
    for &i in order {
        let (r, w) = reads_writes(&does[i])?;
        // (The pairwise test of a range of no bytes is not that of a point:
        // left to it.)
        if r.0 >= r.1 || (w != (0, 0) && w.0 >= w.1) {
            return None;
        }
        ends.extend([r.0, r.1]);
        if w.0 < w.1 {
            ends.extend([w.0, w.1]);
        }
    }
    ends.sort_unstable();
    ends.dedup();
    let index = |a: usize| ends.binary_search(&a).ok();
    let mut reads = LevelIndex::new(ends.len().saturating_sub(1));
    let mut writes = LevelIndex::new(ends.len().saturating_sub(1));
    let mut out = Vec::with_capacity(order.len());
    for &i in order {
        let (r, w) = reads_writes(&does[i])?;
        let (a, b) = (index(r.0)?, index(r.1)?);
        let mut level = writes.query(a, b);
        if w.0 < w.1 {
            let (c, d) = (index(w.0)?, index(w.1)?);
            level = level.max(writes.query(c, d)).max(reads.query(c, d));
            writes.raise(c, d, level + 1);
        }
        reads.raise(a, b, level + 1);
        out.push((i, level));
    }
    Some(out)
}

/// The levels of the steps `order` of `does`: by the index for a batch with
/// many possible pairs, else (and for what the index leaves) the pairwise
/// way. The same levels either way.
pub(super) fn dependency_levels(does: &[Does], order: &[usize]) -> Vec<(usize, u32)> {
    // Fills alone, or a small batch: the pairwise way is cheap, and two trees
    // are not worth making.
    let copies = order.iter().filter(|&&i| matches!(does[i], Does::Copy { len, .. } if len > 0)).count();
    if order.len().saturating_mul(copies) >= 262_144
        && let Some(levels) = indexed_levels(does, order)
    {
        return levels;
    }
    pairwise_levels(does, order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(dst: usize, src: usize, len: usize) -> Does {
        Does::Copy { dst, src, len, asked: true }
    }

    fn fill(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: true, to: true }
    }

    /// The index gives every step the level the pairwise way gives it, on
    /// random batches of fills and copies of every size around the bound;
    /// neighbouring ranges do not meet; a range of no bytes is left to the
    /// pairwise way.
    #[test]
    fn indexed_dependencies_match_pairwise() {
        let mut seed = 0x1234_5678u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for count in [1, 2, 17, 129, 1024, 2800] {
            for _ in 0..8 {
                let does: Vec<_> = (0..count)
                    .map(|_| {
                        let src = random(8192);
                        let dst = random(8192);
                        let len = 1 + random(256);
                        if random(3) == 0 { fill(src, len) } else { copy(dst, src, len) }
                    })
                    .collect();
                let order: Vec<_> = (0..count).filter(|_| random(5) != 0).collect();
                let expected = pairwise_levels(&does, &order);
                assert_eq!(indexed_levels(&does, &order), Some(expected.clone()), "{count} steps");
                assert_eq!(dependency_levels(&does, &order), expected, "{count} steps");
            }
        }
        let adjacent = [copy(32, 0, 16), fill(48, 8), fill(47, 2)];
        assert_eq!(indexed_levels(&adjacent, &[0, 1, 2]), Some(vec![(0, 0), (1, 0), (2, 1)]));
        let empty = [copy(32, 0, 16), fill(33, 0)];
        assert!(indexed_levels(&empty, &[0, 1]).is_none());
        assert_eq!(dependency_levels(&empty, &[0, 1]), pairwise_levels(&empty, &[0, 1]));
    }

    /// Off unless asked for.
    #[test]
    fn the_index_is_off_unless_asked_for() {
        if std::env::var_os("VICTORY_PLAN_INDEXED").is_some() || std::env::var_os("VICTORY_AB").is_some() {
            return;
        }
        assert!(!indexed());
    }
}
