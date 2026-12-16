use blst::min_pk::{PublicKey, SecretKey, Signature};
use blst::*;

pub const DST: &[u8] = b"EGO-BEACON-BLS12381G2-XMD:SHA-256-SSWU-RO-v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fr(blst_fr);

impl Fr {
    pub fn zero() -> Self {
        Fr(blst_fr::default())
    }

    pub fn from_u64(v: u64) -> Self {
        let limbs: [u64; 4] = [v, 0, 0, 0];
        let mut out = blst_fr::default();
        unsafe { blst_fr_from_uint64(&mut out, limbs.as_ptr()) };
        Fr(out)
    }

    pub fn from_wide(bytes: &[u8]) -> Self {
        let mut s = blst_scalar::default();
        if !bytes.is_empty() {
            unsafe { blst_scalar_from_le_bytes(&mut s, bytes.as_ptr(), bytes.len()) };
        }
        Self::from_scalar(&s)
    }

    pub fn from_le32(bytes: &[u8]) -> Option<Self> {
        let b: [u8; 32] = bytes.try_into().ok()?;
        let s = blst_scalar { b };
        unsafe { blst_scalar_fr_check(&s) }.then(|| Self::from_scalar(&s))
    }

    pub fn from_be32(bytes: &[u8]) -> Option<Self> {
        let mut b: [u8; 32] = bytes.try_into().ok()?;
        b.reverse();
        Self::from_le32(&b)
    }

    fn from_scalar(s: &blst_scalar) -> Self {
        let mut out = blst_fr::default();
        unsafe { blst_fr_from_scalar(&mut out, s) };
        Fr(out)
    }

    fn scalar(&self) -> blst_scalar {
        let mut s = blst_scalar::default();
        unsafe { blst_scalar_from_fr(&mut s, &self.0) };
        s
    }

    pub fn to_le32(&self) -> [u8; 32] {
        self.scalar().b
    }

    pub fn to_be32(&self) -> [u8; 32] {
        let mut b = self.to_le32();
        b.reverse();
        b
    }

    pub fn is_zero(&self) -> bool {
        self.0 == blst_fr::default()
    }

    pub fn add(&self, o: &Fr) -> Fr {
        let mut r = blst_fr::default();
        unsafe { blst_fr_add(&mut r, &self.0, &o.0) };
        Fr(r)
    }

    pub fn sub(&self, o: &Fr) -> Fr {
        let mut r = blst_fr::default();
        unsafe { blst_fr_sub(&mut r, &self.0, &o.0) };
        Fr(r)
    }

    pub fn mul(&self, o: &Fr) -> Fr {
        let mut r = blst_fr::default();
        unsafe { blst_fr_mul(&mut r, &self.0, &o.0) };
        Fr(r)
    }

    pub fn inverse(&self) -> Option<Fr> {
        if self.is_zero() {
            return None;
        }
        let mut r = blst_fr::default();
        unsafe { blst_fr_inverse(&mut r, &self.0) };
        Some(Fr(r))
    }
}

fn small_scalar(x: u64) -> ([u8; 32], usize) {
    let mut b = [0u8; 32];
    b[..8].copy_from_slice(&x.to_le_bytes());
    (b, (64 - x.leading_zeros() as usize).max(1))
}

#[derive(Clone, Copy, Debug)]
pub struct G1(blst_p1);

impl G1 {
    pub fn generator() -> Self {
        G1(unsafe { *blst_p1_generator() })
    }

    pub fn identity() -> Self {
        G1(blst_p1::default())
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != 48 {
            return None;
        }
        let mut a = blst_p1_affine::default();
        if unsafe { blst_p1_uncompress(&mut a, b.as_ptr()) } != BLST_ERROR::BLST_SUCCESS {
            return None;
        }
        if unsafe { !blst_p1_affine_in_g1(&a) || blst_p1_affine_is_inf(&a) } {
            return None;
        }
        let mut p = blst_p1::default();
        unsafe { blst_p1_from_affine(&mut p, &a) };
        Some(G1(p))
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        Self::from_bytes(&hex::decode(s).ok()?)
    }

    pub fn to_bytes(&self) -> [u8; 48] {
        let mut out = [0u8; 48];
        unsafe { blst_p1_compress(out.as_mut_ptr(), &self.0) };
        out
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.to_bytes())
    }

    pub fn add(&self, o: &G1) -> G1 {
        let mut r = blst_p1::default();
        unsafe { blst_p1_add_or_double(&mut r, &self.0, &o.0) };
        G1(r)
    }

    pub fn mul(&self, k: &Fr) -> G1 {
        let s = k.scalar();
        let mut r = blst_p1::default();
        unsafe { blst_p1_mult(&mut r, &self.0, s.b.as_ptr(), 255) };
        G1(r)
    }

    pub fn mul_small(&self, x: u64) -> G1 {
        let (b, bits) = small_scalar(x);
        let mut r = blst_p1::default();
        unsafe { blst_p1_mult(&mut r, &self.0, b.as_ptr(), bits) };
        G1(r)
    }

    pub fn is_identity(&self) -> bool {
        unsafe { blst_p1_is_inf(&self.0) }
    }

    pub fn same(&self, o: &G1) -> bool {
        unsafe { blst_p1_is_equal(&self.0, &o.0) }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct G2(blst_p2);

impl G2 {
    pub fn identity() -> Self {
        G2(blst_p2::default())
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != 96 {
            return None;
        }
        let mut a = blst_p2_affine::default();
        if unsafe { blst_p2_uncompress(&mut a, b.as_ptr()) } != BLST_ERROR::BLST_SUCCESS {
            return None;
        }
        if unsafe { !blst_p2_affine_in_g2(&a) || blst_p2_affine_is_inf(&a) } {
            return None;
        }
        let mut p = blst_p2::default();
        unsafe { blst_p2_from_affine(&mut p, &a) };
        Some(G2(p))
    }

    pub fn to_bytes(&self) -> [u8; 96] {
        let mut out = [0u8; 96];
        unsafe { blst_p2_compress(out.as_mut_ptr(), &self.0) };
        out
    }

    pub fn add(&self, o: &G2) -> G2 {
        let mut r = blst_p2::default();
        unsafe { blst_p2_add_or_double(&mut r, &self.0, &o.0) };
        G2(r)
    }

    pub fn mul(&self, k: &Fr) -> G2 {
        let s = k.scalar();
        let mut r = blst_p2::default();
        unsafe { blst_p2_mult(&mut r, &self.0, s.b.as_ptr(), 255) };
        G2(r)
    }

    pub fn is_identity(&self) -> bool {
        unsafe { blst_p2_is_inf(&self.0) }
    }
}

pub fn eval(coeffs: &[Fr], x: u64) -> Fr {
    let xf = Fr::from_u64(x);
    coeffs.iter().rev().fold(Fr::zero(), |acc, c| acc.mul(&xf).add(c))
}

pub fn commit(coeffs: &[Fr]) -> Vec<G1> {
    let g = G1::generator();
    coeffs.iter().map(|c| g.mul(c)).collect()
}

pub fn commitment_at(commits: &[G1], x: u64) -> G1 {
    let mut it = commits.iter().rev();
    let Some(top) = it.next() else { return G1::identity() };
    it.fold(*top, |acc, c| acc.mul_small(x).add(c))
}

pub fn share_matches(commits: &[G1], x: u64, share: &Fr) -> bool {
    !commits.is_empty() && G1::generator().mul(share).same(&commitment_at(commits, x))
}

pub fn lagrange_at_zero(xs: &[u64]) -> Option<Vec<Fr>> {
    let mut seen = std::collections::BTreeSet::new();
    if xs.iter().any(|x| *x == 0 || !seen.insert(*x)) {
        return None;
    }
    xs.iter()
        .map(|&i| {
            let fi = Fr::from_u64(i);
            let (num, den) = xs.iter().filter(|&&j| j != i).fold((Fr::from_u64(1), Fr::from_u64(1)), |(n, d), &j| {
                let fj = Fr::from_u64(j);
                (n.mul(&fj), d.mul(&fj.sub(&fi)))
            });
            Some(num.mul(&den.inverse()?))
        })
        .collect()
}

pub fn combine(parts: &[(u64, Vec<u8>)]) -> Option<[u8; 96]> {
    let xs: Vec<u64> = parts.iter().map(|(x, _)| *x).collect();
    let lambdas = lagrange_at_zero(&xs)?;
    let mut acc = G2::identity();
    for ((_, sig), l) in parts.iter().zip(lambdas.iter()) {
        acc = acc.add(&G2::from_bytes(sig)?.mul(l));
    }
    (!acc.is_identity()).then(|| acc.to_bytes())
}

pub fn sign(share: &Fr, msg: &[u8]) -> Option<[u8; 96]> {
    let sk = SecretKey::from_bytes(&share.to_be32()).ok()?;
    Some(sk.sign(msg, DST, &[]).to_bytes())
}

pub fn verify(sig: &[u8], pk: &G1, msg: &[u8]) -> bool {
    let Ok(pk) = PublicKey::from_bytes(&pk.to_bytes()) else { return false };
    let Ok(sig) = Signature::from_bytes(sig) else { return false };
    sig.verify(true, msg, DST, &[], &pk, true) == BLST_ERROR::BLST_SUCCESS
}

pub fn secret_of(sk: &SecretKey) -> Option<Fr> {
    Fr::from_be32(&sk.to_bytes())
}

pub fn wide_from(context: &str, parts: &[&[u8]]) -> Fr {
    let mut h = blake3::Hasher::new_derive_key(context);
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    let mut out = [0u8; 64];
    h.finalize_xof().fill(&mut out);
    Fr::from_wide(&out)
}

fn pad(shared: &G1, eph: &G1, context: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("ego beacon share pad v1");
    h.update(&shared.to_bytes());
    h.update(&eph.to_bytes());
    h.update(context);
    *h.finalize().as_bytes()
}

fn xor32(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = a[i] ^ b[i];
    }
    out
}

pub fn seal_share(share: &Fr, eph_secret: &Fr, recipient: &G1, context: &[u8]) -> [u8; 32] {
    let eph = G1::generator().mul(eph_secret);
    xor32(&share.to_le32(), &pad(&recipient.mul(eph_secret), &eph, context))
}

pub fn open_share(sealed: &[u8], my_secret: &Fr, eph: &G1, context: &[u8]) -> Option<Fr> {
    let ct: [u8; 32] = sealed.try_into().ok()?;
    Fr::from_le32(&xor32(&ct, &pad(&eph.mul(my_secret), eph, context)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_fr() -> Fr {
        let mut b = [0u8; 64];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
        Fr::from_wide(&b)
    }

    fn poly(t: usize) -> Vec<Fr> {
        (0..t).map(|_| random_fr()).collect()
    }

    #[test]
    fn field_arithmetic_round_trips() {
        let a = random_fr();
        let b = random_fr();
        assert_eq!(a.add(&b).sub(&b), a);
        assert_eq!(a.mul(&b).mul(&b.inverse().unwrap()), a);
        assert_eq!(Fr::from_le32(&a.to_le32()), Some(a));
        assert_eq!(Fr::from_be32(&a.to_be32()), Some(a));
        assert_eq!(Fr::from_u64(7).add(&Fr::from_u64(5)), Fr::from_u64(12));
        assert!(Fr::zero().inverse().is_none());
        assert!(Fr::from_le32(&[0xff; 32]).is_none(), "a value above the field size is refused");
    }

    #[test]
    fn a_share_key_signs_like_an_ordinary_bls_key() {
        let s = random_fr();
        let pk = G1::generator().mul(&s);
        let sk = SecretKey::from_bytes(&s.to_be32()).unwrap();
        assert_eq!(sk.sk_to_pk().to_bytes(), pk.to_bytes());
        assert_eq!(secret_of(&sk), Some(s));
        let sig = sign(&s, b"m").unwrap();
        assert!(verify(&sig, &pk, b"m"));
        assert!(!verify(&sig, &pk, b"other"));
        assert_eq!(G1::from_bytes(&pk.to_bytes()).map(|p| p.to_bytes()), Some(pk.to_bytes()));
        assert!(G1::from_bytes(&[0u8; 48]).is_none());
    }

    #[test]
    fn every_set_of_enough_partials_gives_the_one_group_signature() {
        let t = 5usize;
        let n = 7u64;
        let f = poly(t);
        let commits = commit(&f);
        let pk = commits[0];
        let msg = b"ego/beacon/v1:test";
        let partials: Vec<(u64, Vec<u8>)> = (1..=n)
            .map(|i| {
                let s = eval(&f, i);
                assert!(share_matches(&commits, i, &s));
                let sig = sign(&s, msg).unwrap().to_vec();
                assert!(verify(&sig, &commitment_at(&commits, i), msg));
                (i, sig)
            })
            .collect();
        let whole = sign(&f[0], msg).unwrap();
        let subsets: [&[usize]; 4] = [&[0, 1, 2, 3, 4], &[2, 3, 4, 5, 6], &[0, 2, 4, 5, 6], &[6, 5, 1, 0, 3]];
        for idx in subsets {
            let parts: Vec<(u64, Vec<u8>)> = idx.iter().map(|i| partials[*i].clone()).collect();
            let sig = combine(&parts).unwrap();
            assert_eq!(sig, whole);
            assert!(verify(&sig, &pk, msg));
        }
        let short: Vec<(u64, Vec<u8>)> = partials[..t - 1].to_vec();
        let wrong = combine(&short).unwrap();
        assert!(!verify(&wrong, &pk, msg), "fewer than the threshold cannot make the signature");
        assert!(combine(&[partials[0].clone(), partials[0].clone()]).is_none());
    }

    #[test]
    fn a_wrong_share_does_not_match_the_commitments() {
        let f = poly(3);
        let commits = commit(&f);
        let good = eval(&f, 4);
        assert!(share_matches(&commits, 4, &good));
        assert!(!share_matches(&commits, 5, &good));
        assert!(!share_matches(&commits, 4, &good.add(&Fr::from_u64(1))));
    }

    #[test]
    fn a_sealed_share_opens_only_with_the_recipients_key() {
        let me = random_fr();
        let my_pk = G1::generator().mul(&me);
        let other = random_fr();
        let eph_secret = random_fr();
        let eph = G1::generator().mul(&eph_secret);
        let share = random_fr();
        let sealed = seal_share(&share, &eph_secret, &my_pk, b"ctx");
        assert_eq!(open_share(&sealed, &me, &eph, b"ctx"), Some(share));
        assert_ne!(open_share(&sealed, &other, &eph, b"ctx"), Some(share));
        assert_ne!(open_share(&sealed, &me, &eph, b"other ctx"), Some(share));
    }

    #[test]
    fn group_commitments_add_up_like_the_shares() {
        let dealers: Vec<Vec<Fr>> = (0..4).map(|_| poly(3)).collect();
        let agg: Vec<G1> = (0..3)
            .map(|k| dealers.iter().fold(G1::identity(), |acc, f| acc.add(&G1::generator().mul(&f[k]))))
            .collect();
        for x in 1..=6u64 {
            let s = dealers.iter().fold(Fr::zero(), |acc, f| acc.add(&eval(f, x)));
            assert!(share_matches(&agg, x, &s));
        }
    }
}
