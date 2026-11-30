//! Applying one tick's view and decisions to the service's one [`Lifecycle`]. Plain
//! functions over `&mut Lifecycle`: the lifecycle outlives every tick, so a tick only
//! refreshes what it sees and stages what it wants; the lifecycle decides whether either
//! scraps its next-in-line tx and whether a want is a duplicate.

use std::collections::BTreeMap;

use cardano_sdk::{Input, Output};
use subbit_tx::lifecycle::{Event, Lifecycle};
use subbit_tx::queue;
use subbit_tx::step::Want;

/// Replaces the queue's view of our channel utxos and evicts staged wants that no longer
/// validate against it. On `Err` the previous view is kept.
pub fn refresh(
    lifecycle: &mut Lifecycle,
    outputs: BTreeMap<Input, Output>,
) -> (Result<(), queue::Error>, Vec<Event>) {
    lifecycle.edit(|q| {
        let r = q.replace_utxos(outputs);
        q.evict_invalid();
        r
    })
}

/// Stages each want. A want that no longer validates is skipped and handed back with why.
/// A newer want for a channel replaces the staged one.
pub fn propose(
    lifecycle: &mut Lifecycle,
    wants: impl IntoIterator<Item = (Input, Want)>,
) -> (Vec<(Input, queue::Error)>, Vec<Event>) {
    lifecycle.edit(|q| {
        wants
            .into_iter()
            .filter_map(|(input, want)| q.propose(input.clone(), want).err().map(|e| (input, e)))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use cardano_sdk::{Address, Credential, Hash, address::kind};
    use subbit_core::{Hash28, Tag, VerifyingKey};
    use subbit_l1_dto::{Asset, Constants, Stage};
    use subbit_tx::lifecycle::Config;
    use subbit_tx::queue::{BuildConfig, Queue};
    use subbit_tx::{Channel, NetworkParameters, Variables, validator};

    use super::*;

    fn params() -> NetworkParameters {
        NetworkParameters::for_network("preprod").unwrap()
    }

    fn channel() -> Channel {
        Channel::new(
            Constants::new(
                Tag::from(vec![1]),
                Asset::Lovelace,
                VerifyingKey::from([1u8; 32]),
                Hash28::from([2u8; 28]),
                Hash28::from([3u8; 28]),
                subbit_core::Duration::from_secs(900),
            ),
            Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
        )
    }

    fn plutus_data(datum: impl minicbor::Encode<()>) -> cardano_sdk::PlutusData<'static> {
        let bytes = minicbor::to_vec(datum).expect("encode");
        minicbor_old::decode(&bytes).expect("datum is plutus data")
    }

    fn input() -> Input {
        Input::new(Hash::<32>::from([1u8; 32]), 0)
    }

    fn view() -> BTreeMap<Input, Output> {
        let address: Address<kind::Any> = validator::address(params().network_id, None).into();
        let output = Output::new(address, channel().buffered_value())
            .with_datum(plutus_data(channel().datum()));
        [(input(), output)].into()
    }

    fn lifecycle() -> Lifecycle {
        let wallet: Address<kind::Any> = Address::new(
            params().network_id,
            Credential::from_key(Hash::<28>::from([9u8; 28])),
        )
        .into();
        let mut queue = Queue::new(params(), BuildConfig::default());
        queue.settings_mut().set_change_address(wallet);
        Lifecycle::new(queue, Config::default())
    }

    fn staged(lifecycle: &Lifecycle) -> Vec<Want> {
        lifecycle.queue().wants().values().cloned().collect()
    }

    /// The second tick is applied to the same lifecycle: the same want is not staged
    /// twice, a fresher one replaces it, and a refresh keeps what is staged.
    #[test]
    fn a_second_tick_reuses_the_lifecycle() {
        let mut lc = lifecycle();

        let (r, _) = refresh(&mut lc, view());
        assert!(r.is_ok());
        let (skipped, _) = propose(&mut lc, [(input(), Want::Add { amount: 1 })]);
        assert!(skipped.is_empty());
        assert_eq!(staged(&lc), vec![Want::Add { amount: 1 }]);

        // Tick two: same view, same want.
        let (r, _) = refresh(&mut lc, view());
        assert!(r.is_ok());
        assert_eq!(
            staged(&lc),
            vec![Want::Add { amount: 1 }],
            "refresh keeps wants"
        );
        propose(&mut lc, [(input(), Want::Add { amount: 1 })]);
        assert_eq!(staged(&lc), vec![Want::Add { amount: 1 }], "no duplicate");

        // Tick three: a fresher want replaces the staged one.
        propose(&mut lc, [(input(), Want::Add { amount: 2 })]);
        assert_eq!(staged(&lc), vec![Want::Add { amount: 2 }]);
    }

    #[test]
    fn a_want_for_an_unknown_channel_is_skipped() {
        let mut lc = lifecycle();
        let (skipped, _) = propose(&mut lc, [(input(), Want::Add { amount: 1 })]);
        assert_eq!(skipped.len(), 1);
        assert!(staged(&lc).is_empty());
    }
}
