use crate::secret::b64;
use crate::{Result, TrustError};
use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

pub const UNSEAL_THRESHOLD: u8 = 2;
pub const UNSEAL_SHARES: u8 = 3;

#[derive(Clone, Serialize, Deserialize)]
pub struct Share {
    pub index: u8,
    #[serde(with = "b64")]
    pub bytes: Vec<u8>,
}

impl Drop for Share {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

impl fmt::Debug for Share {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Share({}, {} bytes)", self.index, self.bytes.len())
    }
}

pub fn split(secret: &[u8], k: u8, n: u8) -> Result<Vec<Share>> {
    if k < 2 || k > n {
        return Err(TrustError::InvalidThreshold {
            k: k.into(),
            n: n.into(),
        });
    }
    if secret.is_empty() {
        return Err(TrustError::EmptySecret);
    }
    let degree = usize::from(k - 1);
    let mut coefficients = Zeroizing::new(vec![0u8; secret.len() * degree]);
    rand::fill(coefficients.as_mut_slice());
    Ok((1..=n)
        .map(|x| Share {
            index: x,
            bytes: secret
                .iter()
                .zip(coefficients.chunks_exact(degree))
                .map(|(&constant, higher)| evaluate(constant, higher, x))
                .collect(),
        })
        .collect())
}

pub fn combine(shares: &[Share]) -> Result<Zeroizing<Vec<u8>>> {
    let [first, _, ..] = shares else {
        return Err(TrustError::TooFewShares {
            have: shares.len(),
            need: 2,
        });
    };
    let len = first.bytes.len();
    let mut seen = [false; 256];
    for share in shares {
        if share.index == 0 {
            return Err(TrustError::ZeroShareIndex);
        }
        if std::mem::replace(&mut seen[usize::from(share.index)], true) {
            return Err(TrustError::DuplicateShare(share.index));
        }
        if len == 0 || share.bytes.len() != len {
            return Err(TrustError::ShareLength);
        }
    }
    let mut secret = Zeroizing::new(vec![0u8; len]);
    for share in shares {
        let basis = shares
            .iter()
            .filter(|other| other.index != share.index)
            .fold(1, |acc, other| {
                mul(acc, mul(other.index, inv(other.index ^ share.index)))
            });
        for (out, &y) in secret.iter_mut().zip(&share.bytes) {
            *out ^= mul(basis, y);
        }
    }
    Ok(secret)
}

pub fn split_unseal_key(key: &[u8]) -> Result<Vec<Share>> {
    split(key, UNSEAL_THRESHOLD, UNSEAL_SHARES)
}

fn evaluate(constant: u8, higher: &[u8], x: u8) -> u8 {
    let rest = higher.iter().rev().fold(0, |acc, &c| mul(acc, x) ^ c);
    mul(rest, x) ^ constant
}

fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    for _ in 0..8 {
        product ^= a & (b & 1).wrapping_neg();
        let carry = (a >> 7).wrapping_neg();
        a = (a << 1) ^ (0x1b & carry);
        b >>= 1;
    }
    product
}

fn inv(a: u8) -> u8 {
    let mut power = mul(a, a);
    let mut result = power;
    for _ in 0..6 {
        power = mul(power, power);
        result = mul(result, power);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::seq::SliceRandom;

    fn subset(shares: &[Share], mask: u32) -> Vec<Share> {
        shares
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, s)| s.clone())
            .collect()
    }

    #[test]
    fn field_arithmetic() {
        assert_eq!(mul(0x57, 0x83), 0xc1);
        assert_eq!(mul(0x57, 0x13), 0xfe);
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a)), 1, "inverse of {a}");
        }
    }

    #[test]
    fn every_subset_of_five() {
        let secret: Vec<u8> = (0..32).map(|i| i * 7 + 3).collect();
        for k in 2..=5u8 {
            let shares = split(&secret, k, 5).unwrap();
            assert_eq!(shares.len(), 5);
            for mask in 1u32..32 {
                let picked = subset(&shares, mask);
                let count = picked.len();
                match combine(&picked) {
                    Ok(out) if count >= usize::from(k) => {
                        assert_eq!(*out, secret, "k={k} mask={mask:05b}")
                    }
                    Ok(out) => assert_ne!(*out, secret, "k={k} mask={mask:05b} must not recover"),
                    Err(e) => {
                        assert_eq!(count, 1);
                        assert_eq!(e, TrustError::TooFewShares { have: 1, need: 2 });
                    }
                }
            }
        }
    }

    #[test]
    fn random_secrets_property() {
        let mut rng = rand::rng();
        for _ in 0..200 {
            let len = rand::random_range(1..=64usize);
            let secret: Vec<u8> = (0..len).map(|_| rand::random()).collect();
            let n = rand::random_range(2..=12u8);
            let k = rand::random_range(2..=n);
            let mut shares = split(&secret, k, n).unwrap();
            shares.shuffle(&mut rng);
            let take = rand::random_range(usize::from(k)..=usize::from(n));
            assert_eq!(*combine(&shares[..take]).unwrap(), secret);
            if k > 2 && len >= 16 {
                assert_ne!(*combine(&shares[..usize::from(k) - 1]).unwrap(), secret);
            }
        }
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            split(b"s", 1, 3),
            Err(TrustError::InvalidThreshold { .. })
        ));
        assert!(matches!(
            split(b"s", 4, 3),
            Err(TrustError::InvalidThreshold { .. })
        ));
        assert_eq!(split(b"", 2, 3).unwrap_err(), TrustError::EmptySecret);
        let shares = split(b"secret", 2, 3).unwrap();
        assert_eq!(
            combine(&[shares[0].clone(), shares[0].clone()]).unwrap_err(),
            TrustError::DuplicateShare(1)
        );
        let mut short = shares[1].clone();
        short.bytes.pop();
        assert_eq!(
            combine(&[shares[0].clone(), short]).unwrap_err(),
            TrustError::ShareLength
        );
        let mut zero = shares[1].clone();
        zero.index = 0;
        assert_eq!(
            combine(&[shares[0].clone(), zero]).unwrap_err(),
            TrustError::ZeroShareIndex
        );
        assert_eq!(
            combine(&[]).unwrap_err(),
            TrustError::TooFewShares { have: 0, need: 2 }
        );
    }

    #[test]
    fn unseal_two_of_three() {
        let key = [42u8; 32];
        let shares = split_unseal_key(&key).unwrap();
        assert_eq!(shares.len(), 3);
        assert_eq!(*combine(&shares[1..]).unwrap(), key);
        let json = serde_json::to_string(&shares[0]).unwrap();
        let back: Share = serde_json::from_str(&json).unwrap();
        assert_eq!(*combine(&[back, shares[2].clone()]).unwrap(), key);
    }
}
