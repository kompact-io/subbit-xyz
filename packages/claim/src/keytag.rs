//! Wire-compatible copy of `subbit_gate::Keytag` (CBOR bytes `iou_key ++ tag`).

use subbit_l1_dto::Constants;

use crate::keyring::Keyring;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, minicbor::Decode)]
#[cbor(transparent)]
pub struct Keytag(#[cbor(with = "minicbor::bytes")] Vec<u8>);

impl Keytag {
    pub fn of(constants: &Constants) -> Self {
        let mut bytes = AsRef::<[u8]>::as_ref(constants.iou_key()).to_vec();
        bytes.extend_from_slice(constants.tag().as_ref());
        Self(bytes)
    }
}

/// The validator address is shared with other providers: apply this before
/// `decide::decide`.
pub fn is_ours(constants: &Constants, keyring: &Keyring) -> bool {
    let provider: [u8; 28] = (*constants.provider()).into();
    keyring
        .vkhs()
        .iter()
        .any(|vkh| <[u8; 28]>::from(*vkh) == provider)
}
