// English text of the app: every help message and prose block (explanations,
// empty states, wizard blurbs, confirm warnings). Not here: button labels,
// column headers, field labels, placeholders, engine messages.
//
// Edit the words freely; keep the keys. Groups follow the screens, in the
// order they appear. Another language is a sibling file with the same keys
// (see ../text.js). Values are strings; a function takes the named values the
// sentence mentions, e.g. t("channels.notFetched", { url }). Markup stays in
// the templates, so a sentence around a link or <b> is split into parts.
// `node test/text-keys.mjs` fails on an unused or unknown key.
export default {
  // App banners
  app: {
    update: `A new version is available.`,
    sessionOnly: `Session only: nothing is being saved. Export a backup before you close
      this tab.`,
    persistUnsupported: `This browser cannot promise to keep your data.`,
    persistDenied: `This browser did not agree to keep your data permanently.`,
    persistRisk: `It may be cleared when space is low or after a long time unused, keys
      included.`,
  },

  // Storage problem page
  storage: {
    blocked: {
      title: `This browser won't let the console keep data`,
      lead: `Storage is blocked here (often a private window, or a browser setting).
        You can carry on, but`,
      bold: `nothing will be saved`,
      tail: `: closing this tab loses everything, including any keys you create.`,
      advice: `For anything you want to keep, open the console in a normal window. Or
        carry on and use Settings → Data → Export before you close.`,
    },
    corrupt: {
      title: `Your saved data couldn't be read`,
      lead: `The console has data stored in this browser, but it is not valid.`,
      bold: `Nothing has been changed or deleted`,
      tail: `, and nothing will be saved until you decide below.`,
      restore: `A file made by Export. It replaces the unreadable data.`,
      startOver: `Erases the unreadable data and starts the setup again. Download it first
        if it might matter.`,
    },
  },

  // Setup wizard (first run)
  wizard: {
    start: {
      new: `Set up a fresh console. You can skip anything and finish later.`,
      import: `Restore a file made by Export in Settings → Data.`,
      dev: `The dev-store.json served beside this page.`,
    },
    file: {
      lead: `A file made by Export, or by`,
      tail: `It replaces nothing: there is nothing here yet.`,
    },
    floe: `The Floe server this console reads chain state from.`,
    role: {
      consumer: `Open, top up and close channels with providers.`,
      provider: `Also claim what consumers owe you.`,
    },
    provider: `Optional. A provider to open channels with; its terms are fetched when
      you finish.`,
    wallet: {
      later: `Connect a browser wallet or make a key in Settings → Wallet.`,
      generate: `An embedded key kept in this browser. Shown once for you to back up.`,
      import: `A key you already have, as hex.`,
    },
  },

  // Getting started checklist (Channels tab)
  start: {
    floe: ({ url, network }) => `Floe: ${url || "not set"} (${network})`,
    provider: `Add a provider to open channels with`,
    wallet: `Connect a wallet to sign and submit`,
  },

  // Channels tab
  channels: {
    help: `Channels at the validator, in groups: needs action, in flight (a step
      queued or sent), open, done. Scope: mine are channels whose consumer or
      IOU key you have added (Settings → Keys); known adds parties you have
      labelled and providers you list; all on chain is everything. * after a
      state: not yet final. Click a column header to sort.`,
    empty: `No channels here.`,
    hiddenBySearch: ({ n }) => `${n} hidden by the search`,
    hiddenInKnown: ({ n }) => `${n} more under known`,
    hiddenInAll: ({ n }) => `${n} under all on chain`,
    unsignable: `★ = yours. Steps need a key you hold (Settings → Keys, or the embedded
      wallet).`,
    notFetched: ({ url }) =>
      `Not fetched yet. Refresh to load from Floe (${url}).`,
  },

  // New channel dialog
  newChannel: {
    noProvider: `Add a provider with terms first (Settings → Providers).`,
    tagHelp: `A tag tells apart channels between the same two parties. Left empty, a random one is made.`,
  },

  // Channel page
  channel: {
    notFetched: `Not fetched yet: refresh on Channels.`,
    noMatch: `No channel with keytag`,
    pick: `Several channels share this keytag; pick one:`,
    legend: {
      steps: `open, add, sub, close, settle (the close, struck out)`,
      ends: `elapse (funds back to the consumer), end, terminated (not by a close)`,
      seen: `first seen here (earlier history unknown), other change`,
      moved: `what the step moved; funds and subbed are after it`,
      run: `a run of the same step, folded (expand it)`,
      pending: ({ n }) =>
        `not final yet: k confirmations of the n = ${n} needed. Final steps say nothing.`,
      elapse: `on a close: when the consumer may take the funds back`,
    },
    stampSetup: `Paste it into the app that pays from this channel. It holds this
      channel's IOU signing key: whoever has it can spend the channel's
      funds.`,
    viewSettings: `For this channel only, not saved.`,
    queued: `Queued: a step is waiting for Submit (Tx tab).`,
    noTxs: `None sent from this console.`,
    earlier: `Earlier history not seen (no open among what the index holds).`,
  },

  // Tx tab
  tx: {
    queue: {
      help: `Queued opens and steps. Submit sends them with the connected wallet.`,
      empty: `Nothing queued. Open or change channels from the Channels tab.`,
      stale: `channel no longer in the last refresh`,
      working: `Working until it is final: this can take a few minutes. Keep this page
        open.`,
    },
    claim: {
      help: `Claim queues whichever of Sub or Settle is legal; Sub and Settle force
        one. Amounts here are the IOU's base units.`,
      many: `One per line: keytag,tx_oref,amount,signature (leave tx_oref empty to
        look it up).`,
    },
    inFlight: {
      help: `Sent and not final yet. Each moves to History when it is final or
        refused, or back to the queue if its block is rolled back.`,
      empty: `Nothing in flight.`,
    },
    history: {
      help: `Txs that went final and txs the node refused, newest first.`,
      empty: `No history yet.`,
    },
  },

  // Tx page
  txPage: {
    notFound: `not found (it may have left history).`,
    noSteps: `None recorded.`,
  },

  // Settings → Connections
  connections: {
    help: `Where this console reads the chain from (Floe, and optionally
      subbit-index), the network, and how often it checks they answer.`,
    index: `Index URL: leave empty to compute from Floe directly.`,
    network: `Floe doesn't report its network, so say it here.`,
    networkChange: `Changing network disconnects a browser wallet.`,
    probe: `Connections are not polled while they work: every real request (a sync, a
      terms fetch, a wallet read) updates the icons in the header. A failure is
      re-checked after 10 s, 30 s, 1 m, then every 5 m until it answers again.
      The timer (0 = off) adds a check of every connection at that interval,
      only while this tab is visible. The wallet and providers are checked the
      same way.`,
  },

  // Settings → Providers
  providers: {
    help: `Providers whose terms (asset, close period, confirmation depth) are used
      when you open channels.`,
    fetch: `Ask the provider's URL for its terms.`,
    manual: `Provider key, asset, close period.`,
    later: `Fetch terms later.`,
    removeWarn: `Its terms are forgotten, so you can no longer open channels with it
      until you add it again.`,
  },

  // Settings → Keys
  keys: {
    help: `Signing keys held in this browser. Roles decide what each key can be used
      as.`,
    removeWarn: `The signing key is deleted from this browser. Without a backup it cannot
      be recovered, and channels it owns can no longer be acted on.`,
    generate: `A new random key, shown once for you to back up.`,
    import: `A key you already have, as hex.`,
    known: {
      help: `Consumers and IOU keys you know only by hash or verifying key: no
        signing key is held here.`,
      consumer: `A key hash you open channels for.`,
      iou: `A verifying key whose IOUs you accept.`,
      consumerWarn: `Channels of this consumer are no longer marked as known. Nothing on
        chain changes.`,
      iouWarn: `Channels using this IOU key are no longer marked as known. Nothing on
        chain changes.`,
    },
  },

  // Settings → Wallet
  wallet: {
    help: `The wallet that signs and submits your queue: the key kept in this
      browser, or a browser extension. Switching keeps both.`,
    noExtension: `No browser wallet extension detected.`,
    notConnected: `Not connected. Pick a wallet above.`,
    embedded: `A key kept in this browser's storage. For testing; not for real funds on
      a shared computer.`,
    use: `A key is already stored in this browser.`,
    generate: `Shown once for you to back up.`,
    import: `A key you already have, as hex.`,
    sendWarn: `A payment on chain cannot be undone.`,
    keyScrub: `This deletes the embedded key and delegation. It cannot be undone.`,
    keyReplace: `This replaces the stored key. Back it up first.`,
    refUpload: `Providers usually publish one. Upload your own only for independence.`,
    refTeardown: `Reclaim the ADA locked in this wallet's reference script.`,
  },

  // Settings → Asset classes
  assets: {
    help: `How an asset is displayed: its symbol and decimal places. Amounts can be
      typed with the symbol, e.g. 5 ₳. Lovelace is ₳ with 6 decimals by default.`,
    wizard: `How an asset is shown: a symbol and decimal places.`,
    lovelace: `Override how ₳ is shown.`,
    token: `Identified by policy hash and asset name.`,
    removeWarn: `Amounts of this asset are shown in base units again.`,
  },

  // Settings → Whitelisted validators
  validators: {
    help: `Validator script hashes this console recognises.`,
    removeWarn: `Channels at this validator stop being fetched and listed. Nothing on
      chain changes.`,
  },

  // Settings → Mode
  mode: {
    help: `Your role: consumer, or also provider. How things are shown is under
      Display.`,
    consumer: `Open, top up and close channels with providers.`,
    provider: `Also adds a claim form to the Queue tab, to claim what consumers owe
      you.`,
  },

  // Settings → Display
  display: {
    help: `How numbers, times, tags and histories are shown, everywhere in the app.`,
    precision: `At most this many decimals for any amount, in any asset (rounded,
      trailing zeros dropped). An amount too small to show is written as
      <0.001.`,
    explorer: ({ network }) =>
      `A step's details link its transaction there, on this network (${network}).`,
    poll: `Refreshes the channels (and the wallet's funds) by itself, as the Refresh
      button does. Only while this tab is visible, and never during a sync or a
      submit. Providers' terms are not polled.`,
    channels: `What a channel's state says in the table; a * marks one not yet final.`,
    pageSize: `Channels listed at a time (0 for all).`,
    depth: `Confirmations before a step counts as final, for channels whose
      provider's terms don't say.`,
    tags: `Shows channel tags as text rather than hex. Best effort: bytes that are
      not UTF-8 show as �, and control characters are escaped. Hex is exact.
      Each channel can still be switched on its own, in its Tag cell.`,
    groupRepeats: `In a channel's details, a run of the same step (many subs in a row) is
      one row you can expand. Each details view can also switch this for
      itself.`,
    expandHelp: `Shows these explanations under every (?). Turn it off once you know your
      way around; each (?) still opens its own.`,
    showLogs: `Adds a Log tab with a record of recent events. Messages still appear
      briefly as notifications.`,
    iconsOnly: `Hides the text next to every icon, in the navbar, Settings and buttons.
      The names stay available as tooltips and to screen readers.`,
    showStart: `The checklist on Channels until a Floe, a provider and a wallet are set.
      Its × hides it.`,
  },

  // Settings → Data
  data: {
    help: `Settings and keys are stored in this browser only. Export to back them up;
      the file contains your keys. Export essentials keeps only what nothing
      else can restore (keys, address book, provider URLs, settings): channels
      come back from the chain and terms from the providers.`,
    fileLead: `A file made by Export, or by`,
    replace: `This replaces everything here, including keys. Export first if you need
      the current data.`,
    wipe: `This deletes everything in this browser, including keys. It cannot be
      undone.`,
  },
};
