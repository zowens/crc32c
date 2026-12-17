use crate::hw_tables;
use crate::util::{self, U64Le};
use std::arch::aarch64 as simd;

/// Minimum input for the PMULL-folded path: the first 128 bytes load the
/// eight accumulators; also past the crossover where folding beats the
/// crc32c* instruction chain.
const PMULL_MIN_LENGTH: usize = 128;
// crc32c_pmull loads the first 128 bytes unconditionally.
const _: () = assert!(PMULL_MIN_LENGTH >= 128);

// PMULL fold constants for CRC-32C (Castagnoli). Each pair folds a 128-bit
// accumulator across k zero bytes:
//   folded = clmul(acc.lo, K(8k+63)) ^ clmul(acc.hi, K(8k-1))
// where K(e) = bitreverse32(x^e mod P) << 32 and P = 0x11EDC6F41.
// Pairs, in order: k=128 (main loop), k=64 (merge into four accumulators and
// the last 64-byte block), then k=48/32/16 for the final merge.
const K128: (u64, u64) = (0x6577_b245_0000_0000, 0x7417_153f_0000_0000);
const K64: (u64, u64) = (0x1c19_243b_0000_0000, 0x75bb_a45b_0000_0000);
const K48: (u64, u64) = (0xa46e_f4aa_0000_0000, 0x6051_243f_0000_0000);
const K32: (u64, u64) = (0x33cc_bbbc_0000_0000, 0xa215_8b34_0000_0000);
const K16: (u64, u64) = (0x3743_f7bd_0000_0000, 0x3171_d430_0000_0000);

/// Folds the 128-bit accumulator `x` across 128/64/48/32/16 zero bytes with the
/// matching `K*` pair.
#[inline]
#[target_feature(enable = "aes")]
unsafe fn fold_16(x: simd::uint8x16_t, k: (u64, u64)) -> simd::uint8x16_t {
    let p = simd::vreinterpretq_p64_u8(x);
    let lo = simd::vmull_p64(simd::vgetq_lane_p64(p, 0), k.0);
    let hi = simd::vmull_p64(simd::vgetq_lane_p64(p, 1), k.1);
    simd::veorq_u8(
        simd::vreinterpretq_u8_p128(lo),
        simd::vreinterpretq_u8_p128(hi),
    )
}

/// PMULL-folded CRC-32C over eight 128-bit accumulators, 128 bytes per
/// iteration, merged into four. The sub-64-byte remainder and the 16-byte
/// merge residue are reduced through the crc32c* instructions.
///
/// # Safety
/// The caller must ensure the CPU supports the `crc` and `pmull` features
/// (`aes` is the target feature that enables PMULL) and that
/// `data.len() >= PMULL_MIN_LENGTH`.
#[target_feature(enable = "crc", enable = "aes")]
unsafe fn crc32c_pmull(crci: u32, data: &[u8]) -> u32 {
    debug_assert!(data.len() >= PMULL_MIN_LENGTH);

    let mut c = !crci;

    // Load the first 128 bytes and xor the running CRC into the low 32 bits.
    let ld = |off: usize| simd::vld1q_u8(data.as_ptr().add(off));
    let mut x0 = ld(0);
    let mut x1 = ld(16);
    let mut x2 = ld(32);
    let mut x3 = ld(48);
    let mut x4 = ld(64);
    let mut x5 = ld(80);
    let mut x6 = ld(96);
    let mut x7 = ld(112);
    let seed = simd::vsetq_lane_u32(c, simd::vdupq_n_u32(0), 0);
    x0 = simd::veorq_u8(x0, simd::vreinterpretq_u8_u32(seed));

    // Eight accumulators, 128 bytes per iteration.
    let mut off = 128;
    let end8 = data.len() & !127;
    while off < end8 {
        x0 = simd::veorq_u8(fold_16(x0, K128), ld(off));
        x1 = simd::veorq_u8(fold_16(x1, K128), ld(off + 16));
        x2 = simd::veorq_u8(fold_16(x2, K128), ld(off + 32));
        x3 = simd::veorq_u8(fold_16(x3, K128), ld(off + 48));
        x4 = simd::veorq_u8(fold_16(x4, K128), ld(off + 64));
        x5 = simd::veorq_u8(fold_16(x5, K128), ld(off + 80));
        x6 = simd::veorq_u8(fold_16(x6, K128), ld(off + 96));
        x7 = simd::veorq_u8(fold_16(x7, K128), ld(off + 112));
        off += 128;
    }

    // Merge into four accumulators (x0-x3 sit 64 bytes before x4-x7), then
    // fold the 64-byte block that may remain.
    x0 = simd::veorq_u8(fold_16(x0, K64), x4);
    x1 = simd::veorq_u8(fold_16(x1, K64), x5);
    x2 = simd::veorq_u8(fold_16(x2, K64), x6);
    x3 = simd::veorq_u8(fold_16(x3, K64), x7);
    let end = data.len() & !63;
    if off < end {
        x0 = simd::veorq_u8(fold_16(x0, K64), ld(off));
        x1 = simd::veorq_u8(fold_16(x1, K64), ld(off + 16));
        x2 = simd::veorq_u8(fold_16(x2, K64), ld(off + 32));
        x3 = simd::veorq_u8(fold_16(x3, K64), ld(off + 48));
    }

    // Merge the four accumulators into one 128-bit residue and reduce it
    // through crc32cd (the scalar instruction computes the mod-P reduction).
    let merged = simd::veorq_u8(
        simd::veorq_u8(fold_16(x0, K48), fold_16(x1, K32)),
        simd::veorq_u8(fold_16(x2, K16), x3),
    );
    let m = simd::vreinterpretq_u64_u8(merged);
    c = 0;
    c = simd::__crc32cd(c, simd::vgetq_lane_u64(m, 0));
    c = simd::__crc32cd(c, simd::vgetq_lane_u64(m, 1));

    // Scalar tail for the remaining 0..63 bytes.
    let mut tail = &data[end..];
    while tail.len() >= 8 {
        let mut q = [0u8; 8];
        q.copy_from_slice(&tail[..8]);
        c = simd::__crc32cd(c, u64::from_le_bytes(q));
        tail = &tail[8..];
    }
    if tail.len() >= 4 {
        let mut w = [0u8; 4];
        w.copy_from_slice(&tail[..4]);
        c = simd::__crc32cw(c, u32::from_le_bytes(w));
        tail = &tail[4..];
    }
    for &b in tail {
        c = simd::__crc32cb(c, b);
    }

    !c
}

pub unsafe fn crc32c(crci: u32, buffer: &[u8]) -> u32 {
    // The fold assumes little-endian lanes. It is used on every core with
    // pmull: even on Neoverse N1 it beats the crc32c* path below.
    if cfg!(target_endian = "little")
        && buffer.len() >= PMULL_MIN_LENGTH
        && std::arch::is_aarch64_feature_detected!("pmull")
    {
        return crc32c_pmull(crci, buffer);
    }
    crc32c_hw(crci, buffer)
}

#[target_feature(enable = "crc")]
unsafe fn crc32c_hw(crci: u32, buffer: &[u8]) -> u32 {
    let mut crc0 = !crci;
    let (begin, middle, end) = util::split(buffer);

    // We're effectively cheating by using the software implementation
    // for now. The bit-flips simulate going back-and-forth between
    // the inner computations of the software implementation
    //
    // This needs a little more optimization, and to use the typical
    // crc32cb instruction rather than using the software implementation.
    crc0 = crc_u8(crc0, begin);

    // Most CPUs have a latency of 3 on these instructions,
    // meaning we must use 3 of them at a time, to leverage
    // hardware parallelism.
    //
    // TODO: validate that this is true on ARM
    //
    // First do chunks of size LONG * 3.
    let chunk_size = (hw_tables::LONG * 3) / 8;
    let last_chunk = middle.len() / chunk_size * chunk_size;

    let (middle_first, middle_last) = middle.split_at(last_chunk);

    crc0 = crc_u64_parallel3(crc0, chunk_size, &hw_tables::LONG_TABLE, middle_first);

    // Now do chunks of size SHORT * 3.
    let chunk_size = (hw_tables::SHORT * 3) / 8;
    let last_chunk = middle_last.len() / chunk_size * chunk_size;

    let (middle_last_first, middle_last_last) = middle_last.split_at(last_chunk);

    crc0 = crc_u64_parallel3(crc0, chunk_size, &hw_tables::SHORT_TABLE, middle_last_first);

    // Now the last part, less than SHORT * 3 but still a multiple of 8-bytes.
    crc0 = crc_u64(crc0, middle_last_last);

    !crc_u8(crc0, end)
}

#[inline]
#[target_feature(enable = "crc")]
unsafe fn crc_u8(mut crc: u32, buffer: &[u8]) -> u32 {
    for &next in buffer {
        crc = simd::__crc32cb(crc, next);
    }
    crc
}

#[inline]
#[target_feature(enable = "crc")]
unsafe fn crc_u64(mut crc: u32, words: &[U64Le]) -> u32 {
    for next in words {
        crc = crc_u64_append(crc, next.get());
    }
    crc
}

#[inline]
#[target_feature(enable = "crc")]
unsafe fn crc_u64_append(crc: u32, next: u64) -> u32 {
    simd::__crc32cd(crc, next)
}

#[inline]
#[target_feature(enable = "crc")]
unsafe fn crc_u64_parallel3(
    mut crc0: u32,
    chunk_size: usize,
    table: &hw_tables::CrcTable,
    buffer: &[U64Le],
) -> u32 {
    for chunk in buffer.chunks(chunk_size) {
        let mut crc1 = 0;
        let mut crc2 = 0;

        // Divide it in three.
        let block_size = chunk_size / 3;

        let mut blocks = chunk.chunks(block_size);
        let a = blocks.next().unwrap();
        let b = blocks.next().unwrap();
        let c = blocks.next().unwrap();

        for i in 0..block_size {
            crc0 = crc_u64_append(crc0, a[i].get());
            crc1 = crc_u64_append(crc1, b[i].get());
            crc2 = crc_u64_append(crc2, c[i].get());
        }

        crc0 = table.shift_u32(crc0) ^ crc1;
        crc0 = table.shift_u32(crc0) ^ crc2;
    }
    crc0
}

#[cfg(test)]
mod tests {
    fn test_data() -> Vec<u8> {
        let mut data = vec![0u8; 70_016];
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for b in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        data
    }

    // On CPUs with pmull, crc32c() sends inputs of 128 bytes or more to the
    // fold, so the long and short three-way chunk loops of crc32c_hw are only
    // reached here.
    #[test]
    fn crc32c_hw_matches_software() {
        if !std::arch::is_aarch64_feature_detected!("crc") {
            return;
        }
        let data = test_data();
        for len in (0..9000).step_by(97).chain([65_536, 69_999]) {
            for off in [0, 1, 7] {
                let p = &data[off..off + len];
                let want = crate::sw::crc32c(0x1234_5678, p);
                assert_eq!(
                    unsafe { super::crc32c_hw(0x1234_5678, p) },
                    want,
                    "len={len} off={off}"
                );
            }
        }
    }

    // Calls the fold directly, so it is tested even if dispatch changes.
    #[test]
    fn crc32c_pmull_matches_software() {
        if !(cfg!(target_endian = "little")
            && std::arch::is_aarch64_feature_detected!("crc")
            && std::arch::is_aarch64_feature_detected!("pmull"))
        {
            return;
        }
        let data = test_data();
        for len in (super::PMULL_MIN_LENGTH..=1100).chain([4096, 65_536, 69_999]) {
            for off in [0, 1, 7, 13] {
                for seed in [0, 0x1234_5678] {
                    let p = &data[off..off + len];
                    assert_eq!(
                        unsafe { super::crc32c_pmull(seed, p) },
                        crate::sw::crc32c(seed, p),
                        "len={len} off={off} seed={seed:#x}"
                    );
                }
            }
        }
    }
}
