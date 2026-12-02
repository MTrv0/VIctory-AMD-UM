//! The 64 KiB blocks that hold a texture picked by index uploaded whole
//! (`crate::descriptor::host::told`, `VICTORY_TITLE_WRITES_TELL`): only the
//! title writes the write tracking finds there are passed on to the texture
//! pass, not the many under buffers alone.

use super::{BLOCK, Bits};

/// See the module: a bit per block, set at a texture's upload and never
/// cleared. A block once a texture's mostly stays one, and a write passed on
/// that no slot waits for costs a look-up and nothing else.
static TEXTURE_BLOCKS: Bits = Bits::new();

/// A texture picked by index lies at `[at, at + len)`.
pub(crate) fn texture_blocks(at: usize, len: usize) {
    for block in at / BLOCK..at.saturating_add(len).div_ceil(BLOCK) {
        if !TEXTURE_BLOCKS.any(block, block + 1) {
            TEXTURE_BLOCKS.set(block);
        }
    }
}

/// Whether a texture picked by index lies in a block of `[start, end)`.
pub(crate) fn texture_blocks_any(start: usize, end: usize) -> bool {
    TEXTURE_BLOCKS.any(start / BLOCK, end.div_ceil(BLOCK))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A texture's blocks are found by any range that touches one of them,
    /// and only by those; the block after its last byte is not its.
    #[test]
    fn a_textures_blocks_are_found_by_the_ranges_that_touch_them() {
        // Addresses of this test alone (the bits are the process's).
        let at = 0x6e40_0000_0000usize + 3 * BLOCK + 0x100;
        assert!(!texture_blocks_any(at, at + 1));
        texture_blocks(at, 2 * BLOCK);
        // Blocks 3, 4 and 5 (it ends 0x100 into block 5).
        let block = |k: usize| 0x6e40_0000_0000usize + k * BLOCK;
        assert!(texture_blocks_any(block(3), block(3) + 1));
        assert!(texture_blocks_any(block(5) + 0x80, block(5) + 0x90));
        assert!(texture_blocks_any(block(0), block(4)), "a range over its first block");
        assert!(!texture_blocks_any(block(0), block(3)), "a range that ends where it begins");
        assert!(!texture_blocks_any(block(6), block(9)));
        assert!(!texture_blocks_any(block(2), block(2) + BLOCK - 1));
        // An empty range finds nothing; a range to the address space's end
        // is no harm.
        assert!(!texture_blocks_any(block(4), block(4)));
        assert!(texture_blocks_any(block(1), usize::MAX - BLOCK));
    }
}
