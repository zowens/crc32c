extern crate crc32c;
extern crate rand;

use crc32c::{crc32c, crc32c_append, crc32c_combine};
use rand::RngCore;

#[test]
fn crc_combine() {
    for a_length in 0..12 {
        for b_length in 0..12 {
            let mut a_buf = vec![0u8; a_length];
            let mut b_buf = vec![0u8; b_length];
            rand::rng().fill_bytes(&mut a_buf);
            rand::rng().fill_bytes(&mut b_buf);

            let a = crc32c(&a_buf);
            let b = crc32c(&b_buf);
            let appended = crc32c_append(a, &b_buf);

            let _ = &a_buf.append(&mut b_buf);

            let ab = crc32c(&a_buf);
            let combined = crc32c_combine(a, b, b_length);

            assert_eq!(ab, appended);
            assert_eq!(ab, combined);
        }
    }
}

#[test]
fn crc() {
    let v = crc32c(b"012345678910");
    assert_eq!(0x84_12_E2_81, v);
}

#[test]
fn crc_append() {
    let v = crc32c(b"01234");
    let v = crc32c_append(v, b"5678910");
    assert_eq!(0x84_12_E2_81, v);
}

// Tests the smallest possible message.
#[test]
fn very_small() {
    let v = crc32c(b"1");
    assert_eq!(0x90_F5_99_E3, v);
}

#[test]
fn long_string() {
    let v =
        crc32c(b"This is a very long string which is used to test the CRC-32-Castagnoli function.");
    assert_eq!(0x20_CB_1E_59, v);
}

// Tests a 32-KiB buffer.
#[test]
fn very_big() {
    let buf = String::from("Hello!.\n").repeat(8192 * 4);

    assert_eq!(0x12_BD_91_91, crc32c::crc32c(buf.as_bytes()));
}

// Checks crc32c_append (PMULL-folded on aarch64 from 128 bytes) against a
// bitwise reference.
#[test]
fn crc32c_append_cross_check_dense() {
    fn sw_reference(mut crc: u32, data: &[u8]) -> u32 {
        // Simple bitwise CRC32C, independent of every optimized path.
        crc = !crc;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0x82F6_3B78
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    let mut data = vec![0u8; 4224 + 16];
    let mut s: u32 = 0x1234_5678;
    for byte in data.iter_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (s >> 24) as u8;
    }

    for len in (0..=512usize).chain((513..=4224).step_by(59)) {
        for &offset in &[0usize, 1, 7, 13] {
            let slice = &data[offset..offset + len];
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let init = s;
            assert_eq!(
                crc32c_append(init, slice),
                sw_reference(init, slice),
                "mismatch for len={len} offset={offset}"
            );
        }
    }
}
