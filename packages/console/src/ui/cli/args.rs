//! The command line's shape: clap types only, no behaviour.

use std::path::PathBuf;

use cardano_sdk::{Hash, Input};
use clap::{Parser, Subcommand};
use subbit_core::{Hash28, Signature, VerifyingKey};

#[derive(Parser)]
#[command(
    about = "subbit console: manage channels as a consumer (or, in provider mode, a provider)"
)]
pub(super) struct Cli {
    /// Where the store lives.
    #[arg(
        long,
        env = "SUBBIT_CONSOLE_PATH",
        default_value = "subbit-console.json",
        global = true
    )]
    pub(super) path: PathBuf,
    /// Machine-readable output on stdout.
    #[arg(long, global = true)]
    pub(super) json: bool,
    /// Don't shorten hashes.
    #[arg(long, global = true)]
    pub(super) full: bool,
    #[command(subcommand)]
    pub(super) cmd: Cmd,
}

#[derive(Subcommand)]
pub(super) enum Cmd {
    /// Floe endpoint, network, provider mode.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Fetch from Floe and show every channel with its state and available actions.
    #[command(args_conflicts_with_subcommands = true)]
    Channels {
        /// Confirmation depth when no provider's terms say.
        #[arg(long, default_value_t = 10)]
        depth: u32,
        /// mine (default), known (labelled parties too) or all on chain.
        #[arg(long, value_enum, default_value_t = ScopeArg::Mine)]
        scope: ScopeArg,
        /// Tag, provider or keytag contains this (case-insensitive).
        #[arg(long, default_value = "")]
        search: String,
        #[command(subcommand)]
        cmd: Option<ChannelsCmd>,
    },
    /// What's staged, and what to do with it.
    #[command(subcommand)]
    Queue(QueueCmd),
    /// Show a channel's tag as text (`on`) or hex (`off`).
    Tag { keytag: String, mode: Toggle },
    /// Build, sign (embedded wallet), submit and wait for the queue to land.
    Submit,
    #[command(subcommand)]
    Providers(ProvidersCmd),
    #[command(subcommand)]
    Keyring(KeyringCmd),
    #[command(subcommand)]
    Consumers(ConsumersCmd),
    #[command(subcommand)]
    Iou(IouCmd),
    /// How to show an asset: symbol and decimal places.
    #[command(subcommand)]
    Assets(AssetsCmd),
    #[command(subcommand)]
    Whitelist(WhitelistCmd),
    #[command(subcommand)]
    Wallet(WalletCmd),
    /// The validator's on-chain reference script.
    #[command(subcommand)]
    Reference(ReferenceCmd),
    /// The whole store as JSON.
    Export {
        /// Only what nothing else can restore: keys, address book, provider
        /// URLs, settings.
        #[arg(long)]
        essentials: bool,
    },
    /// Permanently clear the store.
    Delete,
}

#[derive(Clone, clap::ValueEnum)]
pub(super) enum Toggle {
    On,
    Off,
}

#[derive(Subcommand)]
pub(super) enum ConfigCmd {
    Show,
    /// Floe's base URL and the network it serves.
    Floe {
        url: String,
        network: String,
    },
    /// `subbit-index`'s base URL, where channel lineage is read from. Pass
    /// "" to clear it: lineage is then computed from Floe directly.
    Index {
        url: String,
    },
    /// Show or hide provider-admin actions (Sub, Settle, Claim).
    ProviderMode {
        mode: Toggle,
    },
    /// A local devnet: Floe and index URLs, and the seed's `profile.json`.
    Devnet {
        floe: String,
        index: String,
        profile: PathBuf,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(super) enum ScopeArg {
    Mine,
    Known,
    All,
}

impl From<ScopeArg> for crate::Scope {
    fn from(s: ScopeArg) -> Self {
        match s {
            ScopeArg::Mine => Self::Mine,
            ScopeArg::Known => Self::Known,
            ScopeArg::All => Self::All,
        }
    }
}

#[derive(Subcommand)]
pub(super) enum ChannelsCmd {
    /// Print the `StampSetup` line a client's stamp needs for this channel (a secret).
    StampSetup { keytag: String },
}

#[derive(Subcommand)]
pub(super) enum QueueCmd {
    Show,
    /// Stage a new channel from a provider's terms.
    Open {
        /// Provider label (its terms must be known).
        #[arg(long)]
        provider: String,
        /// Label of the iou key.
        #[arg(long)]
        iou: String,
        /// Consumer label; defaults to the embedded wallet.
        #[arg(long)]
        consumer: Option<String>,
        /// Your tag: hex if it parses as hex, else text. `@name` forces text
        /// (`\\@name` for a literal leading `@`). Random 8 bytes if omitted.
        #[arg(long)]
        tag: Option<String>,
        /// Base units (`5000000`) or with the symbol (`5 ₳`, `10.5usd`).
        amount: String,
    },
    /// Top up a channel.
    Add {
        keytag: String,
        amount: String,
    },
    /// Start closing a channel.
    Close {
        keytag: String,
    },
    /// Reclaim a closed channel once its close period has elapsed.
    Elapse {
        keytag: String,
    },
    /// End a settled channel.
    End {
        keytag: String,
    },
    /// Un-queue an Open.
    DropOpen {
        keytag: String,
    },
    /// Un-queue the action(s) on a channel (its keytag).
    DropAction {
        channel: String,
    },
    /// Un-queue everything.
    Clear,
    /// (provider mode) Stage a `Sub` against one channel.
    Sub {
        keytag: String,
        #[arg(long)]
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    },
    /// (provider mode) Stage a `Settle` against one channel.
    Settle {
        keytag: String,
        #[arg(long)]
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    },
    /// (provider mode) Stage whichever of Sub/Settle is legal.
    Claim {
        keytag: String,
        #[arg(long)]
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    },
    /// (provider mode) `Claim` for each `keytag,tx_oref,amount,signature` line of a file.
    ClaimMany {
        file: PathBuf,
    },
}

#[derive(Subcommand)]
pub(super) enum ProvidersCmd {
    /// Save a provider and fetch its terms.
    Add {
        label: String,
        base_url: String,
        /// Save the URL only.
        #[arg(long)]
        no_fetch: bool,
    },
    /// Re-fetch a saved provider's terms.
    Fetch {
        label: String,
    },
    /// Save hand-entered terms (no discovery endpoint).
    Manual {
        label: String,
        base_url: String,
        provider: Hash28,
        #[arg(long, default_value_t = 900)]
        close_period_secs: u64,
        #[arg(long, default_value_t = 10)]
        confirmation_depth: u32,
    },
    Remove {
        label: String,
    },
    List,
}

/// Signing keys. The key itself is read from stdin, never an argument.
#[derive(Subcommand)]
pub(super) enum KeyringCmd {
    /// Add an existing hex seed (read from stdin).
    Add {
        label: String,
        #[arg(long)]
        consumer: bool,
        #[arg(long)]
        iou: bool,
        /// Usable to sign a provider's `Sub`/`Settle`.
        #[arg(long)]
        provider: bool,
    },
    /// Mint a key; its seed is printed once.
    Generate {
        label: String,
        #[arg(long)]
        consumer: bool,
        #[arg(long)]
        iou: bool,
        #[arg(long)]
        provider: bool,
    },
    Remove {
        label: String,
    },
    List,
    /// Print a key's seed, for backup.
    Reveal {
        label: String,
    },
}

#[derive(Subcommand)]
pub(super) enum ConsumersCmd {
    Add {
        label: String,
        vkh: Hash28,
    },
    Remove {
        label: String,
    },
    /// Includes ones derived from keyring entries.
    List,
}

#[derive(Subcommand)]
pub(super) enum IouCmd {
    Add {
        label: String,
        key: VerifyingKey,
    },
    Remove {
        label: String,
    },
    /// Includes ones derived from keyring entries.
    List,
}

#[derive(Subcommand)]
pub(super) enum WhitelistCmd {
    Add { script_hash: Hash<28> },
    Remove { script_hash: Hash<28> },
    List,
}

#[derive(Subcommand)]
pub(super) enum AssetsCmd {
    /// Save a class, e.g. `assets add usd 2 --hash HEX --name 5553444d`.
    /// With no `--hash` it is lovelace (built in as `₳`, 6dp).
    Add {
        symbol: String,
        decimals: u8,
        #[arg(long, requires = "name")]
        hash: Option<Hash28>,
        /// Hex asset name.
        #[arg(long, requires = "hash")]
        name: Option<String>,
    },
    Remove {
        #[arg(long, requires = "name")]
        hash: Option<Hash28>,
        #[arg(long, requires = "hash")]
        name: Option<String>,
    },
    List,
}

#[derive(Subcommand)]
pub(super) enum WalletCmd {
    /// Mint a key; its seed is printed once.
    Generate,
    /// Import a hex seed (read from stdin).
    Import,
    /// Send a plain payment from the wallet.
    Send {
        address: String,
        amount: String,
    },
    /// Move everything (minus `--margin`) to an address, in as many txs as it takes.
    Sweep {
        address: String,
        /// Left behind at the wallet.
        #[arg(long, default_value = "0")]
        margin: String,
        #[arg(long, default_value_t = 30)]
        max_inputs: usize,
    },
    SetDelegation {
        credential_hex: Hash28,
    },
    ClearDelegation,
    /// Delete the key and delegation.
    Scrub,
    /// Print the seed.
    Reveal,
    /// Address on the configured network.
    Address,
    View,
}

#[derive(Subcommand)]
pub(super) enum ReferenceCmd {
    /// Publish the validator as a reference script.
    Upload {
        /// Defaults to the wallet's own address.
        #[arg(long)]
        address: Option<String>,
    },
    /// Reclaim the wallet's reference-script utxo.
    Teardown,
}
