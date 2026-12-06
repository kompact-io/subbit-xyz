//! `Wallet`: address, utxos, signing, submission, wherever the keys live.
//! Modelled on CIP-30. Backend choice is build-time, so `impl Future` rather
//! than `dyn`-safe.
//!
//! `utxos`/`submit` take `&mut self` because `floe_client::Backend` methods do;
//! `&self` would force interior mutability in `Embedded`.

pub mod embedded;
pub mod witness;

use std::collections::BTreeMap;
use std::future::Future;

use cardano_sdk::{
    Address, Hash, Input, NetworkId, Output, Signature, Transaction, Value, VerificationKey,
    address::kind, transaction::state,
};

/// How a wallet's error reads as a submit rejection, so `Mule` never parses
/// error strings itself.
pub trait Classify {
    fn rejection(&self) -> floe_client::Rejection;
}

pub trait Wallet {
    type Error: std::error::Error + Classify + Send + Sync + 'static;

    fn network_id(&self) -> impl Future<Output = Result<NetworkId, Self::Error>>;

    /// The wallet's single address. CIP-30 `getChangeAddress`.
    fn change_address(&self) -> impl Future<Output = Result<Address<kind::Any>, Self::Error>>;

    /// CIP-30 `getUtxos`, without pagination. `None`: can't cover `value`.
    fn utxos(
        &mut self,
        value: Option<Value<u64>>,
    ) -> impl Future<Output = Result<Option<BTreeMap<Input, Output>>, Self::Error>>;

    /// CIP-30 `signTx(tx, partialSign: true)`: one witness, which the caller
    /// attaches.
    fn sign_tx(
        &self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> impl Future<Output = Result<(VerificationKey, Signature), Self::Error>>;

    /// CIP-30 `submitTx`.
    fn submit(
        &mut self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> impl Future<Output = Result<Hash<32>, Self::Error>>;
}
