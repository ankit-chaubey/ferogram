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

use crate::{aes, sha256};
use num_bigint::BigUint;

/// An RSA public key (n, e).
#[derive(Clone)]
pub struct Key {
    n: BigUint,
    e: BigUint,
}

impl Key {
    /// Parse decimal `n` and `e` strings.
    pub fn new(n: &str, e: &str) -> Option<Self> {
        Some(Self {
            n: BigUint::parse_bytes(n.as_bytes(), 10)?,
            e: BigUint::parse_bytes(e.as_bytes(), 10)?,
        })
    }

    /// Parse a PEM-encoded RSA public key as delivered in `cdnPublicKey.public_key`.
    ///
    /// Accepts both PKCS#1 (`BEGIN RSA PUBLIC KEY`) and X.509 SubjectPublicKeyInfo
    /// (`BEGIN PUBLIC KEY`) bodies. Returns `None` on any malformed input.
    pub fn from_pem(pem: &str) -> Option<Self> {
        let b64: String = pem
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("-----"))
            .collect();
        let der = base64_decode(&b64)?;
        let (tag, body, _) = der_read(&der)?;
        if tag != 0x30 {
            return None;
        }
        let (t1, first, rest) = der_read(body)?;
        match t1 {
            // PKCS#1: SEQUENCE { INTEGER n, INTEGER e }
            0x02 => {
                let (t2, e, _) = der_read(rest)?;
                if t2 != 0x02 {
                    return None;
                }
                Some(Self {
                    n: BigUint::from_bytes_be(first),
                    e: BigUint::from_bytes_be(e),
                })
            }
            // SPKI: SEQUENCE { SEQUENCE { oid, null }, BIT STRING { PKCS#1 } }
            0x30 => {
                let (t2, bits, _) = der_read(rest)?;
                if t2 != 0x03 || bits.first() != Some(&0) {
                    return None;
                }
                let (t3, inner, _) = der_read(&bits[1..])?;
                if t3 != 0x30 {
                    return None;
                }
                let (ta, n, rest) = der_read(inner)?;
                let (tb, e, _) = der_read(rest)?;
                if ta != 0x02 || tb != 0x02 {
                    return None;
                }
                Some(Self {
                    n: BigUint::from_bytes_be(n),
                    e: BigUint::from_bytes_be(e),
                })
            }
            _ => None,
        }
    }

    /// MTProto key fingerprint: the low 64 bits (little-endian) of
    /// `SHA1(tl_bytes(n) || tl_bytes(e))`.
    pub fn fingerprint(&self) -> i64 {
        let mut buf = Vec::new();
        tl_bytes(&mut buf, &self.n.to_bytes_be());
        tl_bytes(&mut buf, &self.e.to_bytes_be());
        let h = crate::sha1!(&buf);
        i64::from_le_bytes(h[12..20].try_into().unwrap())
    }
}

/// Read one DER TLV. Returns `(tag, value, remainder)`.
fn der_read(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *data.first()?;
    let l0 = *data.get(1)?;
    let (len, hdr) = if l0 < 0x80 {
        (l0 as usize, 2)
    } else {
        let n = (l0 & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *data.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if data.len() < end {
        return None;
    }
    Some((tag, &data[hdr..end], &data[end..]))
}

fn tl_bytes(out: &mut Vec<u8>, data: &[u8]) {
    let len = data.len();
    if len < 254 {
        out.push(len as u8);
        out.extend_from_slice(data);
        out.extend(std::iter::repeat_n(0u8, (4 - (1 + len) % 4) % 4));
    } else {
        out.push(0xfe);
        out.extend_from_slice(&(len as u32).to_le_bytes()[..3]);
        out.extend_from_slice(data);
        out.extend(std::iter::repeat_n(0u8, (4 - len % 4) % 4));
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u8;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn increment(data: &mut [u8]) {
    let mut i = data.len() - 1;
    loop {
        let (n, overflow) = data[i].overflowing_add(1);
        data[i] = n;
        if overflow {
            i = i.checked_sub(1).unwrap_or(data.len() - 1);
        } else {
            break;
        }
    }
}

/// RSA-encrypt `data` using the MTProto RSA-PAD scheme.
///
/// `random_bytes` must be exactly 224 bytes of secure random data.
/// `data` must be ≤ 144 bytes.
pub fn encrypt_hashed(data: &[u8], key: &Key, random_bytes: &[u8; 224]) -> Vec<u8> {
    assert!(data.len() <= 144, "data too large for RSA-PAD");

    // data_with_padding: 192 bytes
    let mut data_with_padding = Vec::with_capacity(192);
    data_with_padding.extend_from_slice(data);
    data_with_padding.extend_from_slice(&random_bytes[..192 - data.len()]);

    // data_pad_reversed
    let data_pad_reversed: Vec<u8> = data_with_padding.iter().copied().rev().collect();

    let mut temp_key: [u8; 32] = random_bytes[192..].try_into().unwrap();

    let key_aes_encrypted = loop {
        // data_with_hash = data_pad_reversed + SHA256(temp_key + data_with_padding)
        let mut data_with_hash = Vec::with_capacity(224);
        data_with_hash.extend_from_slice(&data_pad_reversed);
        data_with_hash.extend_from_slice(&sha256!(&temp_key, &data_with_padding));

        aes::ige_encrypt(&mut data_with_hash, &temp_key, &[0u8; 32]);

        // temp_key_xor = temp_key XOR SHA256(aes_encrypted)
        let hash = sha256!(&data_with_hash);
        let mut xored = temp_key;
        for (a, b) in xored.iter_mut().zip(hash.iter()) {
            *a ^= b;
        }

        let mut candidate = Vec::with_capacity(256);
        candidate.extend_from_slice(&xored);
        candidate.extend_from_slice(&data_with_hash);

        if BigUint::from_bytes_be(&candidate) < key.n {
            break candidate;
        }
        increment(&mut temp_key);
    };

    let payload = BigUint::from_bytes_be(&key_aes_encrypted);
    let encrypted = payload.modpow(&key.e, &key.n);
    let mut block = encrypted.to_bytes_be();
    while block.len() < 256 {
        block.insert(0, 0);
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    const PKCS1: &str = "-----BEGIN RSA PUBLIC KEY-----
MIIBCgKCAQEAy7qwOGY5H03zNLjADPnn4FGUxjNbIZ2oatrS3oi7oaWcTyRkJo8n
Jd7+zROkQS9XDQTaPlcBDRyOqaHlRNFz7aODe60JhrFvsR77B42h2RdvTv2+42Fz
moS5aP4Q0pbWlv4xbJpaxvmVQuIfGuT+HBDdbAwpfmKIlBedfE5Bfoej1qOAkfNY
/228hNTEmB2/ZGncXyPbbhJqZF79LXTnLBRhPDwy9+RSGu5WCvYEG9k2Domxko1/
4hjqNpnubh4lp4Fk6xl3DMxNKiKEo1iEFzurcojehv3WhwOZyACSS4Pfe5+D9zZW
U0sORyxx6d1YBoKkoB507LJx4TTNW/rM+wIDAQAB
-----END RSA PUBLIC KEY-----";
    const SPKI: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAy7qwOGY5H03zNLjADPnn
4FGUxjNbIZ2oatrS3oi7oaWcTyRkJo8nJd7+zROkQS9XDQTaPlcBDRyOqaHlRNFz
7aODe60JhrFvsR77B42h2RdvTv2+42FzmoS5aP4Q0pbWlv4xbJpaxvmVQuIfGuT+
HBDdbAwpfmKIlBedfE5Bfoej1qOAkfNY/228hNTEmB2/ZGncXyPbbhJqZF79LXTn
LBRhPDwy9+RSGu5WCvYEG9k2Domxko1/4hjqNpnubh4lp4Fk6xl3DMxNKiKEo1iE
Fzurcojehv3WhwOZyACSS4Pfe5+D9zZWU0sORyxx6d1YBoKkoB507LJx4TTNW/rM
+wIDAQAB
-----END PUBLIC KEY-----";

    #[test]
    fn production_key_fingerprint_matches_known_value() {
        let key = Key::new(
            "29379598170669337022986177149456128565388431120058863768162556424047512191330847455146576344487764408661701890505066208632169112269581063774293102577308490531282748465986139880977280302242772832972539403531316010870401287642763009136156734339538042419388722777357134487746169093539093850251243897188928735903389451772730245253062963384108812842079887538976360465290946139638691491496062099570836476454855996319192747663615955633778034897140982517446405334423701359108810182097749467210509584293428076654573384828809574217079944388301239431309115013843331317877374435868468779972014486325557807783825502498215169806323",
            "65537",
        )
        .unwrap();
        assert_eq!(key.fingerprint(), -3414540481677951611);
    }

    #[test]
    fn pem_formats_parse_to_the_same_key() {
        let a = Key::from_pem(PKCS1).expect("pkcs1");
        let b = Key::from_pem(SPKI).expect("spki");
        assert_eq!(a.fingerprint(), 5378648684880867570);
        assert_eq!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn malformed_pem_is_rejected() {
        assert!(Key::from_pem("").is_none());
        assert!(
            Key::from_pem("-----BEGIN RSA PUBLIC KEY-----\n!!!!\n-----END RSA PUBLIC KEY-----")
                .is_none()
        );
        assert!(
            Key::from_pem("-----BEGIN RSA PUBLIC KEY-----\nMAA=\n-----END RSA PUBLIC KEY-----")
                .is_none()
        );
    }
}
