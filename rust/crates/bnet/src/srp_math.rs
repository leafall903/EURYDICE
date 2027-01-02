//! Fixed-width 3072-bit Montgomery modular arithmetic for SRP-6a.
//!
//! Provenance: group modulus `N` and primitive root `g = 5` from OpenWatch
//! Snapshot License 1.0, commit `45b5c2ce` (`internal/srp/srp.go`).
//! Pure safe Rust with zero external bigint dependencies.

use std::cmp::Ordering;
use std::sync::OnceLock;

pub(crate) const GROUP_LEN: usize = 384;
pub(crate) const GENERATOR: u64 = 5;
pub(crate) const FAKE_BLOCKS: usize = 13;
const LIMBS: usize = GROUP_LEN / 8;

/// 3072-bit safe prime `N` from OpenWatch (`g = 5` is a primitive root).
const GROUP_N_HEX: &[u8] = b"\
FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B\
E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718\
3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33\
A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7\
ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864\
D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2\
08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF";

pub(crate) const GROUP_N: U3072 = parse_n_hex(GROUP_N_HEX);
pub(crate) const GROUP_N_MINUS_ONE: U3072 = sub_one(GROUP_N);

/// Exact integer `u * x + a` where each input is 32 big-endian bytes.
pub(crate) fn mul_add_256(u: &[u8; 32], x: &[u8; 32], a: &[u8; 32]) -> [u8; 72] {
    let ul = be32_to_le4(u);
    let xl = be32_to_le4(x);
    let al = be32_to_le4(a);
    let mut prod = [0u64; 9];
    for i in 0..4 {
        let mut carry: u128 = 0;
        let ui = u128::from(ul[i]);
        for j in 0..4 {
            let sum = u128::from(prod[i + j]) + ui * u128::from(xl[j]) + carry;
            prod[i + j] = sum as u64;
            carry = sum >> 64;
        }
        prod[i + 4] += carry as u64;
    }
    let mut carry: u128 = 0;
    for i in 0..4 {
        let sum = u128::from(prod[i]) + u128::from(al[i]) + carry;
        prod[i] = sum as u64;
        carry = sum >> 64;
    }
    for slot in prod.iter_mut().skip(4) {
        let sum = u128::from(*slot) + carry;
        *slot = sum as u64;
        carry = sum >> 64;
    }
    let mut out = [0u8; 72];
    for (i, &limb) in prod.iter().enumerate() {
        let start = (8 - i) * 8;
        out[start..start + 8].copy_from_slice(&limb.to_be_bytes());
    }
    out
}

fn be32_to_le4(bytes: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_be_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]),
        u64::from_be_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]),
        u64::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]),
        u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
    ]
}

/// Fixed-width 3072-bit unsigned integer in little-endian 64-bit limbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct U3072([u64; LIMBS]);

impl U3072 {
    pub(crate) const ZERO: Self = Self([0u64; LIMBS]);
    pub(crate) const ONE: Self = {
        let mut limbs = [0u64; LIMBS];
        limbs[0] = 1;
        Self(limbs)
    };

    pub(crate) const fn from_u64(val: u64) -> Self {
        let mut limbs = [0u64; LIMBS];
        limbs[0] = val;
        Self(limbs)
    }

    pub(crate) fn from_be_bytes(bytes: &[u8; GROUP_LEN]) -> Self {
        let mut limbs = [0u64; LIMBS];
        for (i, limb) in limbs.iter_mut().enumerate() {
            let start = (LIMBS - 1 - i) * 8;
            *limb = u64::from_be_bytes([
                bytes[start],
                bytes[start + 1],
                bytes[start + 2],
                bytes[start + 3],
                bytes[start + 4],
                bytes[start + 5],
                bytes[start + 6],
                bytes[start + 7],
            ]);
        }
        Self(limbs)
    }

    pub(crate) fn from_be_slice(bytes: &[u8]) -> Self {
        let mut padded = [0u8; GROUP_LEN];
        let start = GROUP_LEN.saturating_sub(bytes.len());
        let src_start = bytes.len().saturating_sub(GROUP_LEN);
        padded[start..].copy_from_slice(&bytes[src_start..]);
        Self::from_be_bytes(&padded)
    }

    pub(crate) fn to_be_bytes(self) -> [u8; GROUP_LEN] {
        let mut out = [0u8; GROUP_LEN];
        for (i, &limb) in self.0.iter().enumerate() {
            let start = (LIMBS - 1 - i) * 8;
            out[start..start + 8].copy_from_slice(&limb.to_be_bytes());
        }
        out
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }

    pub(crate) fn cmp(&self, other: &Self) -> Ordering {
        for i in (0..LIMBS).rev() {
            match self.0[i].cmp(&other.0[i]) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        Ordering::Equal
    }

    fn wrapping_add(&self, rhs: &Self) -> (Self, bool) {
        let mut out = [0u64; LIMBS];
        let mut carry: u128 = 0;
        for (i, slot) in out.iter_mut().enumerate() {
            let sum = u128::from(self.0[i]) + u128::from(rhs.0[i]) + carry;
            *slot = sum as u64;
            carry = sum >> 64;
        }
        (Self(out), carry != 0)
    }

    fn wrapping_sub(&self, rhs: &Self) -> Self {
        let mut out = [0u64; LIMBS];
        let mut borrow: u64 = 0;
        for (i, slot) in out.iter_mut().enumerate() {
            let (d1, b1) = self.0[i].overflowing_sub(rhs.0[i]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            *slot = d2;
            borrow = u64::from(b1 || b2);
        }
        Self(out)
    }

    pub(crate) fn add_mod(&self, rhs: &Self, modulus: &Self) -> Self {
        let (sum, carry) = self.wrapping_add(rhs);
        if carry || sum.cmp(modulus) != Ordering::Less {
            sum.wrapping_sub(modulus)
        } else {
            sum
        }
    }

    pub(crate) fn sub_mod(&self, rhs: &Self, modulus: &Self) -> Self {
        if self.cmp(rhs) != Ordering::Less {
            self.wrapping_sub(rhs)
        } else {
            modulus.wrapping_sub(&rhs.wrapping_sub(self))
        }
    }

    pub(crate) fn mul_mod_with(&self, rhs: &Self, ctx: &MontCtx) -> Self {
        ctx.mul_mod(self, rhs)
    }
}

const fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => panic!("invalid hex digit in GROUP_N_HEX"),
    }
}

const fn parse_n_hex(hex: &[u8]) -> U3072 {
    if hex.len() != GROUP_LEN * 2 {
        panic!("GROUP_N_HEX must be exactly 768 hex digits");
    }
    let mut limbs = [0u64; LIMBS];
    let mut i = 0;
    while i < LIMBS {
        let start = (LIMBS - 1 - i) * 16;
        let mut val: u64 = 0;
        let mut j = 0;
        while j < 16 {
            val = (val << 4) | (hex_nibble(hex[start + j]) as u64);
            j += 1;
        }
        limbs[i] = val;
        i += 1;
    }
    U3072(limbs)
}

const fn sub_one(mut x: U3072) -> U3072 {
    x.0[0] = x.0[0].wrapping_sub(1);
    x
}

/// Precomputed Montgomery arithmetic context for `GROUP_N`.
pub(crate) struct MontCtx {
    modulus: U3072,
    n_prime: u64,
    r_mod_n: U3072,
    r2_mod_n: U3072,
}

impl MontCtx {
    fn new(modulus: U3072) -> Self {
        // Newton-Raphson inverse mod 2^64 for odd modulus.0[0].
        let n0 = modulus.0[0];
        let mut inv: u64 = 1;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n0.wrapping_mul(inv)));
        }
        let n_prime = 0u64.wrapping_sub(inv);
        // Since 2^3071 < GROUP_N < 2^3072, 2^3072 mod GROUP_N == 2^3072 - GROUP_N.
        let r_mod_n = U3072::ZERO.wrapping_sub(&modulus);
        let mut r2_mod_n = r_mod_n;
        for _ in 0..(GROUP_LEN * 8) {
            r2_mod_n = r2_mod_n.add_mod(&r2_mod_n, &modulus);
        }
        Self {
            modulus,
            n_prime,
            r_mod_n,
            r2_mod_n,
        }
    }

    /// CIOS Montgomery multiplication: returns `a * b * R^-1 mod modulus`.
    fn mont_mul(&self, a: &U3072, b: &U3072) -> U3072 {
        let mut t = [0u64; LIMBS + 2];
        for i in 0..LIMBS {
            let mut carry: u128 = 0;
            let ai = u128::from(a.0[i]);
            for (j, slot) in t.iter_mut().enumerate().take(LIMBS) {
                let prod = u128::from(*slot) + ai * u128::from(b.0[j]) + carry;
                *slot = prod as u64;
                carry = sum_hi(prod);
            }
            let sum = u128::from(t[LIMBS]) + carry;
            t[LIMBS] = sum as u64;
            t[LIMBS + 1] = sum_hi(sum) as u64;

            let u = u128::from(t[0].wrapping_mul(self.n_prime));
            let first = u128::from(t[0]) + u * u128::from(self.modulus.0[0]);
            let mut c = sum_hi(first);
            for j in 1..LIMBS {
                let prod = u128::from(t[j]) + u * u128::from(self.modulus.0[j]) + c;
                t[j - 1] = prod as u64;
                c = sum_hi(prod);
            }
            let s1 = u128::from(t[LIMBS]) + c;
            t[LIMBS - 1] = s1 as u64;
            t[LIMBS] = t[LIMBS + 1] + (sum_hi(s1) as u64);
            t[LIMBS + 1] = 0;
        }
        let mut limbs = [0u64; LIMBS];
        limbs.copy_from_slice(&t[..LIMBS]);
        let res = U3072(limbs);
        if t[LIMBS] != 0 || res.cmp(&self.modulus) != Ordering::Less {
            res.wrapping_sub(&self.modulus)
        } else {
            res
        }
    }

    pub(crate) fn mul_mod(&self, a: &U3072, b: &U3072) -> U3072 {
        let ab_r_inv = self.mont_mul(a, b);
        self.mont_mul(&ab_r_inv, &self.r2_mod_n)
    }

    pub(crate) fn pow_mod(&self, base: &U3072, exp_be: &[u8]) -> U3072 {
        let Some(first_nz) = exp_be.iter().position(|&b| b != 0) else {
            return U3072::ONE;
        };
        let base_m = self.mont_mul(base, &self.r2_mod_n);
        let mut acc = self.r_mod_n;
        for &byte in &exp_be[first_nz..] {
            for bit in (0..8).rev() {
                acc = self.mont_mul(&acc, &acc);
                if (byte >> bit) & 1 == 1 {
                    acc = self.mont_mul(&acc, &base_m);
                }
            }
        }
        self.mont_mul(&acc, &U3072::ONE)
    }

    pub(crate) fn reduce_416(&self, blocks: &[u8; FAKE_BLOCKS * 32]) -> U3072 {
        let hi = U3072::from_be_slice(&blocks[..32]);
        let mut lo_bytes = [0u8; GROUP_LEN];
        lo_bytes.copy_from_slice(&blocks[32..]);
        let lo_raw = U3072::from_be_bytes(&lo_bytes);
        let lo = if lo_raw.cmp(&self.modulus) != Ordering::Less {
            lo_raw.wrapping_sub(&self.modulus)
        } else {
            lo_raw
        };
        let hi_shifted = self.mul_mod(&hi, &self.r_mod_n);
        hi_shifted.add_mod(&lo, &self.modulus)
    }
}

#[inline]
fn sum_hi(val: u128) -> u128 {
    val >> 64
}

pub(crate) fn mont_ctx() -> &'static MontCtx {
    static CTX: OnceLock<MontCtx> = OnceLock::new();
    CTX.get_or_init(|| MontCtx::new(GROUP_N))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn montgomery_arithmetic_basic_identities() {
        let ctx = mont_ctx();
        let g = U3072::from_u64(GENERATOR);
        assert_eq!(ctx.pow_mod(&g, &[]), U3072::ONE);
        assert_eq!(ctx.pow_mod(&g, &[1]), g);
        assert_eq!(ctx.pow_mod(&g, &[2]), U3072::from_u64(25));
        assert_eq!(ctx.pow_mod(&g, &[3]), U3072::from_u64(125));
        assert_eq!(
            ctx.mul_mod(&GROUP_N_MINUS_ONE, &GROUP_N_MINUS_ONE),
            U3072::ONE
        );
    }
}
