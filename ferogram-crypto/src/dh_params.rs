use num_bigint::BigUint;
use num_traits::Zero;

const MR_ROUNDS: usize = 20;

pub(crate) const KNOWN_P: [u8; 256] = [
    0xc7, 0x1c, 0xae, 0xb9, 0xc6, 0xb1, 0xc9, 0x04, 0x8e, 0x6c, 0x52, 0x2f, 0x70, 0xf1, 0x3f, 0x73,
    0x98, 0x0d, 0x40, 0x23, 0x8e, 0x3e, 0x21, 0xc1, 0x49, 0x34, 0xd0, 0x37, 0x56, 0x3d, 0x93, 0x0f,
    0x48, 0x19, 0x8a, 0x0a, 0xa7, 0xc1, 0x40, 0x58, 0x22, 0x94, 0x93, 0xd2, 0x25, 0x30, 0xf4, 0xdb,
    0xfa, 0x33, 0x6f, 0x6e, 0x0a, 0xc9, 0x25, 0x13, 0x95, 0x43, 0xae, 0xd4, 0x4c, 0xce, 0x7c, 0x37,
    0x20, 0xfd, 0x51, 0xf6, 0x94, 0x58, 0x70, 0x5a, 0xc6, 0x8c, 0xd4, 0xfe, 0x6b, 0x6b, 0x13, 0xab,
    0xdc, 0x97, 0x46, 0x51, 0x29, 0x69, 0x32, 0x84, 0x54, 0xf1, 0x8f, 0xaf, 0x8c, 0x59, 0x5f, 0x64,
    0x24, 0x77, 0xfe, 0x96, 0xbb, 0x2a, 0x94, 0x1d, 0x5b, 0xcd, 0x1d, 0x4a, 0xc8, 0xcc, 0x49, 0x88,
    0x07, 0x08, 0xfa, 0x9b, 0x37, 0x8e, 0x3c, 0x4f, 0x3a, 0x90, 0x60, 0xbe, 0xe6, 0x7c, 0xf9, 0xa4,
    0xa4, 0xa6, 0x95, 0x81, 0x10, 0x51, 0x90, 0x7e, 0x16, 0x27, 0x53, 0xb5, 0x6b, 0x0f, 0x6b, 0x41,
    0x0d, 0xba, 0x74, 0xd8, 0xa8, 0x4b, 0x2a, 0x14, 0xb3, 0x14, 0x4e, 0x0e, 0xf1, 0x28, 0x47, 0x54,
    0xfd, 0x17, 0xed, 0x95, 0x0d, 0x59, 0x65, 0xb4, 0xb9, 0xdd, 0x46, 0x58, 0x2d, 0xb1, 0x17, 0x8d,
    0x16, 0x9c, 0x6b, 0xc4, 0x65, 0xb0, 0xd6, 0xff, 0x9c, 0xa3, 0x92, 0x8f, 0xef, 0x5b, 0x9a, 0xe4,
    0xe4, 0x18, 0xfc, 0x15, 0xe8, 0x3e, 0xbe, 0xa0, 0xf8, 0x7f, 0xa9, 0xff, 0x5e, 0xed, 0x70, 0x05,
    0x0d, 0xed, 0x28, 0x49, 0xf4, 0x7b, 0xf9, 0x59, 0xd9, 0x56, 0x85, 0x0c, 0xe9, 0x29, 0x85, 0x1f,
    0x0d, 0x81, 0x15, 0xf6, 0x35, 0xb1, 0x05, 0xee, 0x2e, 0x4e, 0x15, 0xd0, 0x4b, 0x24, 0x54, 0xbf,
    0x6f, 0x4f, 0xad, 0xf0, 0x34, 0xb1, 0x04, 0x03, 0x11, 0x9c, 0xd8, 0xe3, 0xb9, 0x2f, 0xcc, 0x5b,
];

pub fn check_p_and_g(p: &[u8], g: i32) -> bool {
    if p.len() != 256 || p[0] & 0x80 == 0 {
        return false;
    }
    let big_p = BigUint::from_bytes_be(p);
    let rem = |m: u32| {
        (&big_p % BigUint::from(m))
            .to_u32_digits()
            .first()
            .copied()
            .unwrap_or(0)
    };
    let residue = match g {
        2 => rem(8) == 7,
        3 => rem(3) == 2,
        4 => true,
        5 => matches!(rem(5), 1 | 4),
        6 => matches!(rem(24), 19 | 23),
        7 => matches!(rem(7), 3 | 5 | 6),
        _ => false,
    };
    residue && (p == KNOWN_P || is_safe_prime(&big_p))
}

fn is_safe_prime(p: &BigUint) -> bool {
    is_prime(p) && is_prime(&((p - 1u8) >> 1))
}

fn is_prime(n: &BigUint) -> bool {
    const SMALL: [u32; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
    if n < &BigUint::from(2u8) {
        return false;
    }
    for s in SMALL {
        let s = BigUint::from(s);
        if n == &s {
            return true;
        }
        if (n % &s).is_zero() {
            return false;
        }
    }
    let n_minus_1 = n - 1u8;
    let shift = n_minus_1.trailing_zeros().unwrap_or(0);
    let d = &n_minus_1 >> shift;
    let span = n - 3u8;
    let width = n.bits().div_ceil(8) as usize;
    let mut buf = vec![0u8; width];
    'witness: for _ in 0..MR_ROUNDS {
        getrandom::fill(&mut buf).expect("OS RNG unavailable");
        let a = BigUint::from_bytes_be(&buf) % &span + 2u8;
        let mut x = a.modpow(&d, n);
        if x == BigUint::from(1u8) || x == n_minus_1 {
            continue;
        }
        for _ in 1..shift {
            x = x.modpow(&BigUint::from(2u8), n);
            if x == n_minus_1 {
                continue 'witness;
            }
        }
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prime() -> Vec<u8> {
        KNOWN_P.to_vec()
    }

    #[test]
    fn known_prime_accepts_only_valid_generators() {
        let p = prime();
        for g in [3, 4, 7] {
            assert!(check_p_and_g(&p, g), "g = {g}");
        }
        for g in [-1, 0, 1, 2, 5, 6, 8] {
            assert!(!check_p_and_g(&p, g), "g = {g}");
        }
    }

    #[test]
    fn miller_rabin_agrees_that_the_known_prime_is_safe() {
        assert!(is_safe_prime(&BigUint::from_bytes_be(&KNOWN_P)));
    }

    #[test]
    fn wrong_size_is_rejected() {
        assert!(!check_p_and_g(&prime()[1..], 3));
        let mut small = prime();
        small[0] &= 0x7f;
        assert!(!check_p_and_g(&small, 3));
    }

    #[test]
    fn composite_of_the_right_size_is_rejected() {
        let mut p = BigUint::from_bytes_be(&prime()) + 2u8;
        assert!(!check_p_and_g(&p.to_bytes_be(), 4));
        p = BigUint::from_bytes_be(&prime()) + 1u8;
        assert!(!check_p_and_g(&p.to_bytes_be(), 4));
    }

    #[test]
    fn miller_rabin_on_small_numbers() {
        for n in [2u32, 3, 41, 7919, 104729] {
            assert!(is_prime(&BigUint::from(n)), "{n}");
        }
        for n in [0u32, 1, 4, 91, 561, 1105, 41041, 104730] {
            assert!(!is_prime(&BigUint::from(n)), "{n}");
        }
    }

    #[test]
    fn safe_prime_needs_a_prime_half() {
        for n in [23u32, 47, 59, 83, 107] {
            assert!(is_safe_prime(&BigUint::from(n)), "{n}");
        }
        for n in [13u32, 29, 31, 53, 91] {
            assert!(!is_safe_prime(&BigUint::from(n)), "{n}");
        }
    }
}
