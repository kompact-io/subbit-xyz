//! CLI skin over `Ctx`: parses arguments, does native I/O, and hands every
//! result to `render::Render`, the only thing here that prints.

mod args;
mod io;
mod render;

use std::str::FromStr;

use cardano_sdk::{Credential, Hash};
use clap::Parser;
use serde_json::json;

use crate::{Ctx, Error, ManualTerms, OpenRequest, SigningKeyHex};
use args::*;
use io::*;
use render::Render;

pub fn run() -> Result<(), Error> {
    let cli = Cli::parse();
    let r = Render::new(cli.json, cli.full);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let mut ctx = load(&cli.path)?;
        let mut dirty = false;
        let result = dispatch(cli.cmd, &mut ctx, &r, &mut dirty, &cli.path).await;
        // Even a failed submit has moved the queue (rollbacks): persist first.
        if dirty {
            save(&ctx, &cli.path)?;
        }
        result
    });
    if let Err(e) = &result {
        r.error(e);
    }
    result
}

async fn dispatch(
    cmd: Cmd,
    ctx: &mut Ctx,
    r: &Render,
    dirty: &mut bool,
    store: &std::path::Path,
) -> Result<(), Error> {
    match cmd {
        Cmd::Config(c) => match c {
            ConfigCmd::Show => {
                r.note(format!("lineage source: {:?}", ctx.lineage_source()));
                r.out(ctx.config())?
            }
            ConfigCmd::Floe { url, network } => {
                ctx.config_set_floe(url, network)?;
                *dirty = true;
                r.out(ctx.config())?;
            }
            ConfigCmd::Index { url } => {
                ctx.config_set_index(url);
                *dirty = true;
                r.out(ctx.config())?;
            }
            ConfigCmd::ProviderMode { mode } => {
                ctx.config_set_provider_mode(matches!(mode, Toggle::On));
                *dirty = true;
                r.out(ctx.config())?;
            }
            ConfigCmd::Devnet {
                floe,
                index,
                profile,
            } => {
                let devnet = crate::config::Devnet::from_profile_file(&profile)?;
                ctx.config_set_devnet(floe, index, devnet);
                *dirty = true;
                r.out(ctx.config())?;
            }
        },
        Cmd::Channels {
            cmd: Some(ChannelsCmd::StampSetup { keytag }),
            ..
        } => {
            let setup = ctx.stamp_setup_for_keytag(&keytag)?;
            r.secret(&keytag, &setup.to_string())?;
        }
        Cmd::Channels {
            depth,
            scope,
            search,
            cmd: None,
        } => {
            let mut backend = floe(ctx).await?;
            // The synced lineage lives next to the store, so a run is a delta.
            let sync = io::sync_path(store);
            ctx.sync_state_import(&io::read_sync(&sync));
            let live = ctx.refresh_all(&mut backend, io::fork()).await?;
            io::write_sync(&sync, &ctx.sync_state_export());
            *dirty = true;
            r.note(format!("{live} live txo(s)"));
            let query = crate::ChannelQuery {
                scope: scope.into(),
                search,
                expand_done: true,
                ..Default::default()
            };
            let list = ctx.channel_list(&query, depth, ctx.wallet_vkh(), 0)?;
            r.channel_list(&list)?;
        }
        Cmd::Queue(q) => queue(q, ctx, r, dirty)?,
        Cmd::Tag { keytag, mode } => {
            ctx.channel_set_tag_unicode(&keytag, matches!(mode, Toggle::On));
            *dirty = true;
            r.out(&json!({ "keytag": keytag, "is_tag_unicode": ctx.tag_as_text(&keytag), "overrides_default": ctx.tag_overridden(&keytag) }))?;
        }
        Cmd::Submit => {
            let mut backend = floe(ctx).await?;
            let mut wallet = submitter(ctx, subbit_wallet::Policy::DEFAULT).await?;
            *dirty = true;
            let clock = wallet.clock().clone();
            let hash = crate::sync_and_submit(
                wallet.wallet_mut(),
                &mut backend,
                &clock,
                ctx,
                0,
                &mut |p| {
                    if let Some(line) = p.line {
                        r.note(line);
                    }
                },
            )
            .await?;
            r.out(&json!({ "tx": hash.to_string() }))?;
        }
        Cmd::Providers(p) => match p {
            ProvidersCmd::Add {
                label,
                base_url,
                no_fetch,
            } => {
                if no_fetch {
                    ctx.providers_set(
                        label,
                        crate::ProviderEntry {
                            base_url,
                            terms: None,
                            fetched_at: None,
                        },
                    );
                } else {
                    let body = http_get(&Ctx::providers_terms_url(&base_url)).await?;
                    ctx.providers_ingest(label, base_url, &body, now_secs())?;
                }
                *dirty = true;
                r.out(&rows(
                    "label",
                    "base_url",
                    ctx.providers_list()
                        .into_iter()
                        .map(|(l, e)| (l, &e.base_url)),
                ))?;
            }
            ProvidersCmd::Fetch { label } => {
                let base_url = ctx
                    .providers_list()
                    .into_iter()
                    .find(|(l, _)| **l == label)
                    .map(|(_, e)| e.base_url.clone())
                    .ok_or_else(|| Error::LabelNotFound(label.clone()))?;
                let body = http_get(&Ctx::providers_terms_url(&base_url)).await?;
                ctx.providers_ingest(label.clone(), base_url, &body, now_secs())?;
                *dirty = true;
                r.note(format!("fetched terms for {label}"));
            }
            ProvidersCmd::Manual {
                label,
                base_url,
                provider,
                close_period_secs,
                confirmation_depth,
            } => {
                let manual = serde_json::from_value::<ManualTerms>(json!({
                    "provider": provider, "close_period_secs": close_period_secs, "confirmation_depth": confirmation_depth,
                }))?;
                ctx.providers_set_manual(label, base_url, manual);
                *dirty = true;
            }
            ProvidersCmd::Remove { label } => {
                *dirty = ctx.providers_remove(&label);
                r.out(&json!({ "removed": *dirty }))?;
            }
            ProvidersCmd::List => r.out(&ctx.providers_rows())?,
        },
        Cmd::Keyring(k) => match k {
            KeyringCmd::Add {
                label,
                consumer,
                iou,
                provider,
            } => {
                let key = SigningKeyHex::from_str(&read_secret(r, "signing key (hex)")?)
                    .map_err(|e| Error::Key(e.to_string()))?;
                ctx.keyring_add(label, key, consumer, iou, provider)?;
                *dirty = true;
            }
            KeyringCmd::Generate {
                label,
                consumer,
                iou,
                provider,
            } => {
                let key =
                    ctx.keyring_generate(label.clone(), consumer, iou, provider, entropy())?;
                *dirty = true;
                r.note(format!("generated {label} -- the seed below is shown once"));
                r.secret(&label, &hex::encode(key.to_bytes()))?;
            }
            KeyringCmd::Remove { label } => {
                *dirty = ctx.keyring_remove(&label);
                r.out(&json!({ "removed": *dirty }))?;
            }
            KeyringCmd::List => r.out(&ctx.keyring_labels())?,
            KeyringCmd::Reveal { label } => match ctx.keyring_reveal(&label) {
                Some(key) => r.secret(&label, &hex::encode(key.to_bytes()))?,
                None => return Err(Error::LabelNotFound(label)),
            },
        },
        Cmd::Consumers(c) => match c {
            ConsumersCmd::Add { label, vkh } => {
                ctx.consumers_add(label, vkh)?;
                *dirty = true;
            }
            ConsumersCmd::Remove { label } => {
                *dirty = ctx.consumers_remove(&label);
                r.out(&json!({ "removed": *dirty }))?;
            }
            ConsumersCmd::List => r.out(&rows("label", "vkh", ctx.consumers_effective()))?,
        },
        Cmd::Iou(c) => match c {
            IouCmd::Add { label, key } => {
                ctx.iou_add(label, key)?;
                *dirty = true;
            }
            IouCmd::Remove { label } => {
                *dirty = ctx.iou_remove(&label);
                r.out(&json!({ "removed": *dirty }))?;
            }
            IouCmd::List => r.out(&rows("label", "key", ctx.iou_effective()))?,
        },
        Cmd::Assets(a) => match a {
            AssetsCmd::Add {
                symbol,
                decimals,
                hash,
                name,
            } => {
                ctx.assets_set(asset_of(hash, name)?, symbol, decimals)?;
                *dirty = true;
            }
            AssetsCmd::Remove { hash, name } => {
                *dirty = ctx.assets_remove(&asset_of(hash, name)?);
                r.out(&json!({ "removed": *dirty }))?;
            }
            AssetsCmd::List => {
                let saved = ctx.assets_saved();
                let human: Vec<_> = saved
                    .iter()
                    .map(|c| {
                        let asset = match &c.asset {
                            subbit_core::Asset::Lovelace => "lovelace".to_string(),
                            subbit_core::Asset::Native { hash, name } => format!("{hash}.{}", hex::encode(name)),
                        };
                        json!({ "symbol": c.symbol, "decimals": c.decimals, "asset": asset, "example": ctx.amount_text(&c.asset, 12_345_678) })
                    })
                    .collect();
                r.out_as(&saved, &human)?;
            }
        },
        Cmd::Whitelist(w) => match w {
            WhitelistCmd::Add { script_hash } => {
                ctx.whitelist_add(script_hash);
                *dirty = true;
            }
            WhitelistCmd::Remove { script_hash } => {
                *dirty = ctx.whitelist_remove(&script_hash);
                r.out(&json!({ "removed": *dirty }))?;
            }
            WhitelistCmd::List => r.out(ctx.whitelist())?,
        },
        Cmd::Wallet(w) => match w {
            WalletCmd::Generate => {
                let key = ctx.wallet_generate(entropy());
                *dirty = true;
                r.note("generated -- the seed below is shown once");
                r.secret("wallet", &subbit_wallet::reveal_hex(&key))?;
            }
            WalletCmd::Import => {
                ctx.wallet_import(&read_secret(r, "signing key (hex)")?)?;
                *dirty = true;
                r.note("embedded wallet key imported");
            }
            WalletCmd::SetDelegation { credential_hex } => {
                ctx.wallet_set_delegation(Credential::from_key(Hash::<28>::from(
                    <[u8; 28]>::from(credential_hex),
                )));
                *dirty = true;
            }
            WalletCmd::ClearDelegation => {
                ctx.wallet_clear_delegation();
                *dirty = true;
            }
            WalletCmd::Scrub => {
                ctx.wallet_scrub();
                *dirty = true;
                r.note("embedded wallet scrubbed");
            }
            WalletCmd::Reveal => match ctx.wallet_reveal() {
                Some(key) => r.secret("wallet", &subbit_wallet::reveal_hex(&key))?,
                None => r.warn("no key configured"),
            },
            WalletCmd::Address => match ctx.wallet_address(ctx.config().network_id()?) {
                Some(a) => {
                    r.out(&json!({ "network": ctx.config().network, "address": a.to_string() }))?
                }
                None => r.warn("no wallet key configured"),
            },
            WalletCmd::Send { address, amount } => {
                let lovelace = ctx.parse_amount(&subbit_core::Asset::Lovelace, &amount)?;
                let to = cardano_sdk::Address::from_str(&address)
                    .map_err(|e| Error::Wallet(e.to_string()))?;
                let mut wallet = embedded(ctx).await?;
                r.note("sending -- waiting for it to land");
                let hash = crate::send_payment(
                    &mut wallet,
                    &ctx.config().network_parameters()?,
                    to,
                    lovelace,
                )
                .await?;
                r.out(&json!({ "tx": hash.to_string(), "amount": ctx.amount_text(&subbit_core::Asset::Lovelace, lovelace) }))?;
            }
            WalletCmd::Sweep {
                address,
                margin,
                max_inputs,
            } => {
                let margin = ctx.parse_amount(&subbit_core::Asset::Lovelace, &margin)?;
                let to = cardano_sdk::Address::from_str(&address)
                    .map_err(|e| Error::Wallet(e.to_string()))?;
                let mut wallet = submitter(ctx, subbit_wallet::Policy::DEFAULT).await?;
                r.note("sweeping -- waiting for each batch to land");
                let txs = crate::sweep(
                    &mut wallet,
                    &ctx.config().network_parameters()?,
                    to,
                    max_inputs,
                    margin,
                )
                .await?;
                r.out(&json!({ "transactions": txs }))?;
            }
            WalletCmd::View => r.out(&ctx.wallet_view())?,
        },
        Cmd::Reference(c) => {
            let mut wallet = embedded(ctx).await?;
            let parameters = ctx.config().network_parameters()?;
            let hash = match c {
                ReferenceCmd::Upload { address } => {
                    let address = address
                        .map(|a| cardano_sdk::Address::from_str(&a))
                        .transpose()
                        .map_err(|e| Error::Wallet(e.to_string()))?;
                    crate::upload_reference_script(&mut wallet, &parameters, address).await?
                }
                ReferenceCmd::Teardown => {
                    crate::teardown_reference_script(&mut wallet, &parameters).await?
                }
            };
            r.out(&json!({ "tx": hash.to_string() }))?;
        }
        Cmd::Export { essentials: false } => r.document(&*ctx)?,
        Cmd::Export { essentials: true } => r.document(&ctx.essentials())?,
        Cmd::Delete => {
            *ctx = Ctx::default();
            *dirty = true;
            r.note("all data deleted");
        }
    }
    Ok(())
}

fn queue(cmd: QueueCmd, ctx: &mut Ctx, r: &Render, dirty: &mut bool) -> Result<(), Error> {
    use subbit_tx::step::Want;
    let mut want = |ctx: &mut Ctx, keytag: String, w: Want| -> Result<(), Error> {
        let step = w.label();
        let replaced = ctx.queue_want(&keytag, w).map_err(|e| {
            Error::Queue(format!(
                "{e} (run `channels` first to load the live channels)"
            ))
        })?;
        *dirty = true;
        r.out(&json!({ "queued": step, "keytag": keytag, "replaced": replaced }))
    };
    match cmd {
        QueueCmd::Show => {
            let view = ctx.tx_view(0);
            let section = &view.queue;
            let opens: Vec<_> = section
                .open_rows
                .iter()
                .map(|o| json!({ "keytag": o.keytag, "tag": o.tag_text, "provider": o.provider, "amount": o.amount_text, "close period": o.close_period_text }))
                .collect();
            let actions: Vec<_> = section
                .actions
                .iter()
                .map(|a| json!({ "channel": a.channel, "action": a.action, "amount": a.amount_text, "known": a.live }))
                .collect();
            let txs = |rows: &[crate::TxRow]| -> Vec<serde_json::Value> {
                rows.iter()
                    .map(|t| {
                        let steps: Vec<String> = t
                            .steps
                            .iter()
                            .map(|s| match &s.amount_text {
                                Some(a) => {
                                    format!("{} {a} on {}", s.step, crate::fmt_short(&s.keytag))
                                }
                                None => format!("{} on {}", s.step, crate::fmt_short(&s.keytag)),
                            })
                            .collect();
                        json!({
                            "tx": t.id, "state": t.state_text, "progress": t.progress_text,
                            "at": t.at_text, "reason": t.message, "steps": steps.join(", "),
                        })
                    })
                    .collect()
            };
            r.out_as(&view, &json!({ "opens": opens, "actions": actions, "in_flight": txs(&view.in_flight), "history": txs(&view.history), "ready": section.ready }))?;
        }
        QueueCmd::Open {
            provider,
            iou,
            consumer,
            tag,
            amount,
        } => {
            let amount = ctx.parse_open_amount(&provider, &amount)?;
            let (tag, is_tag_unicode) = match tag {
                Some(input) => crate::parse_tag(&input, None)?,
                None => (Ctx::new_tag(entropy()), false),
            };
            let req = OpenRequest {
                tag,
                is_tag_unicode,
                provider,
                iou,
                consumer: ctx.resolve_consumer(consumer.as_deref())?,
                amount,
            };
            let tag = crate::tag_text(&req.tag, is_tag_unicode);
            let keytag = ctx.queue_open(req)?;
            *dirty = true;
            r.out(&json!({ "queued": "Open", "keytag": keytag, "tag": tag }))?;
        }
        QueueCmd::Add { keytag, amount } => {
            let amount = ctx.parse_channel_amount(&keytag, &amount)?;
            want(ctx, keytag, Want::Add { amount })?
        }
        QueueCmd::Close { keytag } => want(ctx, keytag, Want::Close)?,
        QueueCmd::Elapse { keytag } => want(ctx, keytag, Want::Elapse)?,
        QueueCmd::End { keytag } => want(ctx, keytag, Want::End)?,
        QueueCmd::DropOpen { keytag } => {
            *dirty = ctx.queue_drop_open(&keytag);
            r.out(&json!({ "removed": *dirty }))?;
        }
        QueueCmd::DropAction { channel } => {
            let n = ctx.queue_drop_action(&channel);
            *dirty = n > 0;
            r.out(&json!({ "removed": n }))?;
        }
        QueueCmd::Clear => {
            ctx.queue_drop_all_opens();
            ctx.queue_drop_all_intents();
            *dirty = true;
        }
        QueueCmd::Sub {
            keytag,
            tx_oref,
            amount,
            signature,
        } => {
            let o = ctx.sub(&keytag, tx_oref, amount, signature);
            *dirty = true;
            r.out(&o?)?;
        }
        QueueCmd::Settle {
            keytag,
            tx_oref,
            amount,
            signature,
        } => {
            let o = ctx.settle(&keytag, tx_oref, amount, signature);
            *dirty = true;
            r.out(&o?)?;
        }
        QueueCmd::Claim {
            keytag,
            tx_oref,
            amount,
            signature,
        } => {
            let rows = ctx.claim_rows(&keytag, tx_oref, amount, signature)?;
            *dirty = true;
            report_claims(r, &rows)?;
        }
        QueueCmd::ClaimMany { file } => {
            let rows = ctx.claim_lines(&std::fs::read_to_string(&file)?)?;
            *dirty = true;
            report_claims(r, &rows)?;
        }
    }
    Ok(())
}

fn report_claims(r: &Render, rows: &[crate::ClaimRow]) -> Result<(), Error> {
    let failed = rows.iter().filter(|c| c.error.is_some()).count();
    if failed > 0 {
        r.warn(format!("{failed} of {} could not be queued", rows.len()));
    }
    r.out(&rows)
}
