use crate::{Iou, Signature, Tag, VerifyingKey};

/// Raw Ed25519 verification: `sig` over `msg`, checked against `key`.
///
/// Accepts exactly what the chain accepts. Plutus's
/// `verifyEd25519Signature` (the validator's `verify_ed25519_signature`)
/// is libsodium's `crypto_sign_verify_detached`, which rejects:
/// - a non-canonical `s`;
/// - a small-order or non-canonical key;
/// - a small-order `R`.
///
/// It checks the cofactorless equation. dalek's `verify_strict` does all
/// of that except the key-encoding check, which `is_canonical_point`
/// adds. A laxer check (cryptoxide's, or dalek's plain `verify`) accepts
/// signatures the chain rejects. For example, a consumer who knows its own
/// secret scalar `a` can sign with `R` = identity and `s = k·a`. The gate
/// would then serve against an IOU the provider can never claim.
pub fn verify(key: &VerifyingKey, msg: &[u8], sig: &Signature) -> bool {
    let key: &[u8; 32] = key.as_ref();
    if !is_canonical_point(key) {
        return false;
    }
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
        return false;
    };
    key.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig.as_ref()))
        .is_ok()
}

/// libsodium's `ge25519_is_canonical`: the encoded `y` (sign bit
/// cleared) is below p = 2^255 - 19.
fn is_canonical_point(bytes: &[u8; 32]) -> bool {
    let top = bytes[31] & 0x7f == 0x7f;
    let middle = bytes[1..31].iter().all(|b| *b == 0xff);
    !(top && middle && bytes[0] >= 0xed)
}

/// Verifies an iou's signature was made by `iou_key` over `(tag, iou.amount())`.
pub fn verify_iou(iou_key: &VerifyingKey, tag: &Tag, iou: &Iou) -> bool {
    verify(iou_key, &iou.tbs(tag.clone()).to_vec(), iou.signature())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_a_real_signature() {
        let (sk, pk) = cryptoxide::ed25519::keypair(&[7u8; 32]);
        let msg = b"subbit";
        let sig = cryptoxide::ed25519::signature(msg, &sk);

        let key = VerifyingKey::from(pk);
        let sig = Signature::from(sig);

        assert!(verify(&key, msg, &sig));
        assert!(!verify(&key, b"not subbit", &sig));
    }

    #[test]
    fn verify_iou_matches_signed_tag_and_amount() {
        let (sk, pk) = cryptoxide::ed25519::keypair(&[9u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"my-tag".to_vec());

        let amount = 42u64;
        let tbs = crate::TagTbs::new(tag.clone(), amount).to_vec();
        let sig = Signature::from(cryptoxide::ed25519::signature(&tbs, &sk));
        let iou = Iou::new(amount, sig);

        assert!(verify_iou(&key, &tag, &iou));
        assert!(!verify_iou(&key, &Tag::from(b"other-tag".to_vec()), &iou));
    }

    /// Signed with `R` = identity and `s = k·a` by a holder of the
    /// secret (seed `[42; 32]`). The chain rejects a small-order `R`, so
    /// `verify` must too.
    #[test]
    fn rejects_a_small_order_r_the_chain_rejects() {
        let pk: [u8; 32] =
            hex::decode("197f6b23e16c8532c6abc838facd5ea789be0c76b2920334039bfa8b3d368d61")
                .unwrap()
                .try_into()
                .unwrap();
        let sig: [u8; 64] = hex::decode(
            "0100000000000000000000000000000000000000000000000000000000000000\
             c2bb36865157a9a7b7d8934f6ea383ccc651a5910b51d6200c1375befc9cf40f",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let msg = b"tag-amount 1000000000";
        assert!(!verify(&VerifyingKey::from(pk), msg, &Signature::from(sig)));
    }

    #[test]
    fn canonical_point_check_rejects_y_at_or_above_p() {
        let mut p = [0xffu8; 32];
        p[0] = 0xed;
        p[31] = 0x7f; // y = p
        assert!(!is_canonical_point(&p));
        p[31] = 0xff; // sign bit doesn't matter
        assert!(!is_canonical_point(&p));
        p[0] = 0xec; // y = p - 1
        assert!(is_canonical_point(&p));
        p[0] = 0xed;
        p[17] = 0xfe;
        assert!(is_canonical_point(&p));
    }

    #[test]
    fn rejects_a_non_canonical_s() {
        let (sk, pk) = cryptoxide::ed25519::keypair(&[3u8; 32]);
        let msg = b"subbit";
        let mut sig = cryptoxide::ed25519::signature(msg, &sk);
        // s + L encodes the same scalar non-canonically.
        const L: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9,
            0xde, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let mut carry = 0u16;
        for i in 0..32 {
            let v = sig[32 + i] as u16 + L[i] as u16 + carry;
            sig[32 + i] = v as u8;
            carry = v >> 8;
        }
        assert_eq!(carry, 0, "s + L fits in 32 bytes for this key");
        assert!(!verify(&VerifyingKey::from(pk), msg, &Signature::from(sig)));
    }
}
