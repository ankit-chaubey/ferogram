/*
 * Copyright (c) 2024-2026 Ankit Chaubey <ankitchaubey.dev@gmail.com>
 * https://github.com/ankit-chaubey
 *
 * Portions copyright 2020 - developers of the `grammers` project.
 * Derived from https://github.com/Lonami/grammers (Lonami).
 *
 * Project: ferogram
 * Website: https://ferogram.dev
 *
 * Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
 * https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
 * <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
 * This file may not be copied, modified, or distributed except according
 * to those terms.
 */

#![allow(deprecated)]

use aes::Aes256;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

/// Encrypt `buffer` in-place with AES-256-IGE.
/// `buffer.len()` must be a multiple of 16.
pub fn ige_encrypt(buffer: &mut [u8], key: &[u8; 32], iv: &[u8; 32]) {
    assert_eq!(buffer.len() % 16, 0);
    let cipher = Aes256::new(&Array::from(*key));

    let mut iv1: [u8; 16] = iv[..16].try_into().unwrap();
    let mut iv2: [u8; 16] = iv[16..].try_into().unwrap();
    let mut next_iv2 = [0u8; 16];

    for block in buffer.chunks_mut(16) {
        next_iv2.copy_from_slice(block);
        for i in 0..16 {
            block[i] ^= iv1[i];
        }
        let mut b = Array::from(<[u8; 16]>::try_from(&*block).unwrap());
        cipher.encrypt_block(&mut b);
        for i in 0..16 {
            block[i] = b[i];
        }
        for i in 0..16 {
            block[i] ^= iv2[i];
        }
        iv1.copy_from_slice(block);
        std::mem::swap(&mut iv2, &mut next_iv2);
    }
}

/// Encrypt/decrypt `buffer` in-place with AES-256-CTR (symmetric).
/// `key` = 32 bytes, `iv` = 16 bytes (full block = counter starting value).
pub fn ctr_crypt(buffer: &mut [u8], key: &[u8; 32], iv: &[u8; 16]) {
    use ctr::Ctr128BE;
    use ctr::cipher::{Array, KeyIvInit, StreamCipher};
    let mut cipher = Ctr128BE::<Aes256>::new(&Array::from(*key), &Array::from(*iv));
    cipher.apply_keystream(buffer);
}

/// Return the AES-CTR IV for a CDN chunk starting at `byte_offset`.
///
/// The last four bytes of `base_iv` are replaced by `byte_offset / 16` as a
/// big-endian `u32`, the way Telegram Desktop and gotd do it. The other twelve
/// bytes stay as the server sent them.
pub fn ctr_iv_at_offset(base_iv: &[u8; 16], byte_offset: u64) -> [u8; 16] {
    let mut iv = *base_iv;
    iv[12..].copy_from_slice(&((byte_offset / 16) as u32).to_be_bytes());
    iv
}

/// Decrypt `buffer` in-place with AES-256-IGE.
/// `buffer.len()` must be a multiple of 16.
pub fn ige_decrypt(buffer: &mut [u8], key: &[u8; 32], iv: &[u8; 32]) {
    assert_eq!(buffer.len() % 16, 0);
    let cipher = Aes256::new(&Array::from(*key));

    let mut iv1: [u8; 16] = iv[..16].try_into().unwrap();
    let mut iv2: [u8; 16] = iv[16..].try_into().unwrap();
    let mut next_iv1 = [0u8; 16];

    for block in buffer.chunks_mut(16) {
        next_iv1.copy_from_slice(block);
        for i in 0..16 {
            block[i] ^= iv2[i];
        }
        let mut b = Array::from(<[u8; 16]>::try_from(&*block).unwrap());
        cipher.decrypt_block(&mut b);
        for i in 0..16 {
            block[i] = b[i];
        }
        for i in 0..16 {
            block[i] ^= iv1[i];
        }
        std::mem::swap(&mut iv1, &mut next_iv1);
        iv2.copy_from_slice(block);
    }
}

#[cfg(test)]
mod ctr_tests {
    use super::*;

    #[test]
    fn iv_at_offset_replaces_only_the_counter_bytes() {
        let base = [9u8; 16];
        let iv = ctr_iv_at_offset(&base, 32);
        assert_eq!(&iv[..12], &base[..12]);
        assert_eq!(&iv[12..], &2u32.to_be_bytes());
        // Not an addition: the old tail bytes do not leak into the counter.
        assert_ne!(iv, {
            let n = u128::from_be_bytes(base).wrapping_add(2);
            n.to_be_bytes()
        });
    }

    #[test]
    fn iv_at_offset_zero_uses_a_zero_counter() {
        let iv = ctr_iv_at_offset(&[7u8; 16], 0);
        assert_eq!(&iv[12..], &[0, 0, 0, 0]);
    }

    #[test]
    fn chunks_match_one_pass_when_the_iv_counter_starts_at_zero() {
        // Server IVs start with a zero counter, so per-chunk decryption equals
        // decrypting the whole stream.
        let key = [7u8; 32];
        let mut base = [3u8; 16];
        base[12..].fill(0);
        let plain: Vec<u8> = (0..=255u8).cycle().take(1024).collect();

        let mut whole = plain.clone();
        ctr_crypt(&mut whole, &key, &base);

        let mut pieced = Vec::new();
        for (i, part) in plain.chunks(256).enumerate() {
            let mut buf = part.to_vec();
            let iv = ctr_iv_at_offset(&base, (i * 256) as u64);
            ctr_crypt(&mut buf, &key, &iv);
            pieced.extend_from_slice(&buf);
        }
        assert_eq!(pieced, whole);
    }
}
