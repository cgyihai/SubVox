//! Word-at-a-time versions of the per-pixel hot loops.
//!
//! Every rendered frame is swept several times — clear undefined RGB under
//! transparent pixels, compare against the previous bitmap, test whether a
//! frame is empty. Written byte-by-byte with an `if alpha == 0` branch these
//! do not vectorise; rewritten on the 4-byte pixel as one `u32` with a
//! branchless mask they do, which on a 1080p canvas is the difference between
//! several full-frame passes at a few hundred Mpix/s and the same passes at a
//! few Gpix/s.
//!
//! The results are **bit-identical** to the byte-wise versions — the zero-
//! tolerance `bdn-diff` gate proves it — so this is purely a codegen change.
//!
//! A pixel is `[c0, c1, c2, alpha]`; alpha is always the fourth byte. On a
//! little-endian target that is the high byte of the native-endian `u32`, so
//! `alpha == 0` is `word & ALPHA_MASK == 0`. The renderer targets Windows x64
//! only, so little-endian is asserted at compile time rather than handled.

const _: () = assert!(
    cfg!(target_endian = "little"),
    "pixel fast paths assume a little-endian target (Windows x64)"
);

/// Alpha occupies the high byte of the native-endian pixel word.
const ALPHA_MASK: u32 = 0xFF00_0000;

/// `0xFFFF_FFFF` when the pixel is visible, `0` when fully transparent.
#[inline(always)]
fn keep_mask(word: u32) -> u32 {
    0u32.wrapping_sub((word & ALPHA_MASK != 0) as u32)
}

/// Zero every fully-transparent pixel's RGB (VSFilterMod may leave garbage
/// there); visible pixels are untouched. A transparent pixel already has
/// alpha 0, so zeroing the whole word clears RGB and leaves alpha 0.
#[inline]
pub fn clear_transparent_u32(pixels: &mut [u8]) {
    for chunk in pixels.chunks_exact_mut(4) {
        let word = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let cleared = word & keep_mask(word);
        chunk.copy_from_slice(&cleared.to_ne_bytes());
    }
}

/// Clear `current`'s transparent RGB in place and report whether it then equals
/// `previous`. Short-circuits on the first differing pixel, exactly like the
/// byte-wise comparison it replaces.
#[inline]
pub fn match_and_clear_u32(current: &mut [u8], previous: &[u8]) -> bool {
    current
        .chunks_exact_mut(4)
        .zip(previous.chunks_exact(4))
        .all(|(chunk, prev)| {
            let word = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let cleared = word & keep_mask(word);
            chunk.copy_from_slice(&cleared.to_ne_bytes());
            cleared == u32::from_ne_bytes([prev[0], prev[1], prev[2], prev[3]])
        })
}

/// Whether every pixel is fully transparent. Short-circuits on the first
/// visible pixel.
#[inline]
pub fn all_transparent_u32(pixels: &[u8]) -> bool {
    pixels
        .chunks_exact(4)
        .all(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) & ALPHA_MASK == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A byte-wise reference the word versions must match exactly.
    fn clear_ref(pixels: &mut [u8]) {
        for p in pixels.chunks_exact_mut(4) {
            if p[3] == 0 {
                p[0] = 0;
                p[1] = 0;
                p[2] = 0;
            }
        }
    }

    #[test]
    fn clear_matches_bytewise_reference() {
        let source: Vec<u8> = (0..=255).cycle().take(4 * 1000).collect();
        let mut a = source.clone();
        let mut b = source;
        clear_transparent_u32(&mut a);
        clear_ref(&mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn match_clears_and_compares_like_the_reference() {
        // Identical but for garbage RGB under a transparent pixel: must match
        // after clearing, and the garbage must be zeroed in `current`.
        let previous = vec![0, 0, 0, 0, 10, 20, 30, 255];
        let mut current = vec![7, 8, 9, 0, 10, 20, 30, 255];
        assert!(match_and_clear_u32(&mut current, &previous));
        assert_eq!(&current[..4], &[0, 0, 0, 0]);

        let previous = vec![10, 20, 30, 255];
        let mut current = vec![10, 20, 31, 255];
        assert!(!match_and_clear_u32(&mut current, &previous));
    }

    #[test]
    fn transparency_test_matches_reference() {
        assert!(all_transparent_u32(&[0, 0, 0, 0, 9, 9, 9, 0]));
        assert!(!all_transparent_u32(&[0, 0, 0, 0, 9, 9, 9, 1]));
        assert!(all_transparent_u32(&[]));
    }
}
