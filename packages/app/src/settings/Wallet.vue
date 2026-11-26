<script setup>
import { computed, ref } from "vue";
import {
  host,
  store,
  view,
  run,
  note,
  J,
  entropy,
  secret,
  download,
  connectCip30,
  connectEmbedded,
  disconnectWallet,
  refreshWalletInfo,
  withWallet,
} from "../engine.js";
import Card from "../components/Card.vue";
import Mono from "../components/Mono.vue";
import SecretCard from "../components/SecretCard.vue";
import Wizard from "../components/Wizard.vue";
import { ask } from "../confirm.js";
import Tiles from "../components/Tiles.vue";

const cfg = view((s) => J(s.configJson()));
const wv = view((s) => J(s.walletViewJson()));
const cip30 = computed(() =>
  Object.keys(window.cardano ?? {}).filter((k) => window.cardano[k]?.enable),
);
const walletName = (k) => window.cardano[k].name ?? k;

// One click to switch between the wallets this browser can use. Each keeps its
// own settings (the embedded key stays stored, the extension is remembered).
const hasKey = computed(() => wv.value.has_key);
const active = computed(() =>
  host.session?.backend === "embedded" ? "embedded" : (host.session?.key ?? ""),
);
const switchTo = (what) =>
  run(async () => {
    if (what === "embedded") await connectEmbedded();
    else await connectCip30(what);
  });
const setUpEmbedded = () => open("connect");
const ada = (l) =>
  (l / 1e6).toLocaleString(undefined, { maximumFractionDigits: 6 });
const info = computed(() => host.walletInfo);

const editing = ref(null); // null | "connect" | "send" | "key" | "ref"
const open = (k) => (editing.value = k);
const close = () => (editing.value = null);

// --- set up the embedded wallet: where its key comes from (one page; the hex
// field shows when importing). A browser extension is one click above, no form.
const keyHow = ref("");
const keyHex = ref("");
const connectSteps = computed(() => [
  {
    key: "key",
    title: "Key",
    ok: !!keyHow.value && (keyHow.value !== "import" || !!keyHex.value.trim()),
  },
]);
const keyHows = computed(() => [
  ...(wv.value.has_key
    ? [
        {
          value: "use",
          title: "Use the stored key",
          blurb: "A key is already stored in this browser.",
        },
      ]
    : []),
  {
    value: "generate",
    title: wv.value.has_key ? "Replace with a new key" : "Generate a key",
    blurb: "Shown once for you to back up.",
  },
  {
    value: "import",
    title: "Import a key",
    blurb: "A key you already have, as hex.",
  },
]);
const connect = async () => {
  if (keyHow.value === "generate")
    secret.value = {
      what: "embedded wallet",
      hex: store.value.walletGenerate(entropy(32)),
    };
  else if (keyHow.value === "import")
    store.value.walletImport(keyHex.value.trim());
  await connectEmbedded();
  keyHow.value = keyHex.value = "";
};
const reveal = () =>
  run(
    () =>
      (secret.value = {
        what: "embedded wallet",
        hex: store.value.walletReveal(),
      }),
  );
const disconnect = disconnectWallet;

// --- send: one page, then an are-you-sure with the amount and recipient
const sendTo = ref("");
const sendAmount = ref("");
const sendAll = ref(false);
const sendSteps = computed(() => [
  {
    key: "send",
    title: "Send",
    ok: !!sendTo.value.trim() && (sendAll.value || !!sendAmount.value.trim()),
  },
]);
const send = async () => {
  const sure = await ask({
    title: "Send?",
    what: `${sendAll.value ? "everything" : sendAmount.value} to ${sendTo.value.trim()}`,
    warn: "A payment on chain cannot be undone.",
    label: "Send",
    icon: "send",
    danger: false,
  });
  if (!sure) throw new Error("Cancelled: nothing was sent.");
  if (sendAll.value)
    note(
      `swept in ${await withWallet((w) => w.sweep(store.value.sweepBegin(sendTo.value.trim(), "0")))} tx(s)`,
    );
  else
    note(
      `sent, tx ${await withWallet((w) => w.sendPayment(store.value.paymentBegin(sendTo.value.trim(), sendAmount.value)))}`,
    );
};

// --- manage key: action -> (hex | delegation | confirm)
const keyAction = ref("");
const keyInput = ref("");
const keySteps = computed(() => [
  { key: "action", title: "What to do", ok: !!keyAction.value },
  ...(keyAction.value === "import"
    ? [{ key: "hex", title: "Key", ok: !!keyInput.value.trim() }]
    : []),
  ...(keyAction.value === "delegation"
    ? [{ key: "deleg", title: "Delegation", ok: true }]
    : []),
  ...(keyAction.value === "generate" || keyAction.value === "scrub"
    ? [{ key: "confirm", title: "Confirm", ok: true }]
    : []),
]);
const keyActions = [
  { value: "generate", title: "Replace with a new key" },
  { value: "import", title: "Import a key" },
  { value: "delegation", title: "Set or clear the delegation" },
  { value: "scrub", title: "Delete the key" },
];
const manageKey = async () => {
  const v = keyInput.value.trim();
  if (keyAction.value === "generate")
    secret.value = {
      what: "embedded wallet",
      hex: store.value.walletGenerate(entropy(32)),
    };
  else if (keyAction.value === "import") store.value.walletImport(v);
  else if (keyAction.value === "delegation")
    v
      ? store.value.walletSetDelegation(v)
      : store.value.walletClearDelegation();
  else {
    store.value.walletScrub();
    if (host.session?.backend === "embedded") await disconnect();
  }
  // a new key replaces the live embedded wallet too
  if (
    (keyAction.value === "generate" || keyAction.value === "import") &&
    host.session?.backend === "embedded"
  )
    await connectEmbedded();
  keyAction.value = keyInput.value = "";
};

// --- reference script: upload | tear down
const refAction = ref("");
const refAddr = ref("");
const refSteps = computed(() => [
  { key: "action", title: "What to do", ok: !!refAction.value },
  ...(refAction.value === "upload"
    ? [{ key: "target", title: "Target", ok: true }]
    : []),
]);
const refActions = [
  {
    value: "upload",
    title: "Upload",
    blurb:
      "Providers usually publish one. Upload your own only for independence.",
  },
  {
    value: "teardown",
    title: "Tear down",
    blurb: "Reclaim the ADA locked in this wallet's reference script.",
  },
];
const manageRef = async () => {
  if (refAction.value === "upload")
    note(
      `uploaded, tx ${await withWallet((w) => w.uploadReferenceScript(store.value.referenceBegin(refAddr.value.trim() || undefined)))}`,
    );
  else
    note(
      `torn down, tx ${await withWallet((w) => w.teardownReferenceScript(store.value.referenceBegin(undefined)))}`,
    );
  refAction.value = refAddr.value = "";
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <SecretCard />

  <Wizard
    v-if="editing === 'connect'"
    title="Set up the embedded wallet"
    :steps="connectSteps"
    finish-label="Use it"
    :finish="connect"
    @done="close"
    @cancel="close"
  >
    <template #key>
      <p class="dim">
        A key kept in this browser's storage. For testing; not for real funds on
        a shared computer.
      </p>
      <Tiles v-model="keyHow" :options="keyHows" />
      <label v-if="keyHow === 'import'"
        >Key (hex) <input v-model="keyHex" placeholder="hex key to import"
      /></label>
    </template>
  </Wizard>

  <Wizard
    v-else-if="editing === 'send'"
    title="Send"
    :steps="sendSteps"
    finish-label="Send…"
    :finish="send"
    @done="close"
    @cancel="close"
  >
    <template #send>
      <label
        >Recipient address <input v-model="sendTo" placeholder="address"
      /></label>
      <label class="check"
        ><input type="checkbox" v-model="sendAll" /> send everything
        (sweep)</label
      >
      <label v-if="!sendAll"
        >Amount
        <input v-model="sendAmount" placeholder="amount: 5 ₳ or lovelace"
      /></label>
    </template>
  </Wizard>

  <Wizard
    v-else-if="editing === 'key'"
    title="Manage key"
    :steps="keySteps"
    :finish="manageKey"
    @done="close"
    @cancel="close"
  >
    <template #action
      ><Tiles v-model="keyAction" :options="keyActions"
    /></template>
    <template #hex>
      <label
        >Key (hex) <input v-model="keyInput" placeholder="hex key to import"
      /></label>
    </template>
    <template #deleg>
      <label
        >Delegation (blank clears it)
        <input v-model="keyInput" placeholder="28-byte hex delegation"
      /></label>
    </template>
    <template #confirm>
      <p class="err">
        {{
          keyAction === "scrub"
            ? "This deletes the embedded key and delegation. It cannot be undone."
            : "This replaces the stored key. Back it up first."
        }}
      </p>
    </template>
  </Wizard>

  <Wizard
    v-else-if="editing === 'ref'"
    title="Reference script"
    :steps="refSteps"
    finish-label="Go"
    :finish="manageRef"
    @done="close"
    @cancel="close"
  >
    <template #action
      ><Tiles v-model="refAction" :options="refActions"
    /></template>
    <template #target>
      <label
        >Target address
        <input
          v-model="refAddr"
          placeholder="target address (default: this wallet)"
      /></label>
    </template>
  </Wizard>

  <Card
    v-else
    title="Wallet"
    info="The wallet that signs and submits your queue: the key kept in this browser, or a browser extension. Switching keeps both."
  >
    <div class="row" role="group" aria-label="Wallet to use" id="wallet-pick">
      <button
        :class="{ on: active === 'embedded' }"
        :aria-pressed="active === 'embedded'"
        :disabled="host.walletBusy > 0"
        @click="hasKey ? switchTo('embedded') : setUpEmbedded()"
      >
        <Icon name="key" /><span class="lbl">{{
          hasKey ? "Embedded" : "Set up embedded…"
        }}</span>
      </button>
      <button
        v-for="k in cip30"
        :key="k"
        :class="{ on: active === k }"
        :aria-pressed="active === k"
        :disabled="host.walletBusy > 0"
        @click="switchTo(k)"
      >
        <Icon name="wallet" /><span class="lbl">{{ walletName(k) }}</span>
      </button>
      <button
        v-if="host.session"
        :disabled="host.walletBusy > 0"
        @click="disconnect"
      >
        <Icon name="logout" /><span class="lbl">Disconnect</span>
      </button>
    </div>
    <p v-if="!cip30.length" class="dim">
      No browser wallet extension detected.
    </p>

    <template v-if="!host.session">
      <p class="dim">Not connected. Pick a wallet above.</p>
    </template>
    <template v-else>
      <dl class="kv" id="wallet-info">
        <dt>Wallet</dt>
        <dd>{{ host.session.name }}</dd>
        <dt>Network</dt>
        <dd>{{ cfg.network }}</dd>
        <template v-if="info">
          <dt>Balance</dt>
          <dd>
            <b>{{ ada(info.lovelace) }} ₳</b
            ><span v-if="info.assets" class="dim">
              + {{ info.assets }} asset{{ info.assets === 1 ? "" : "s" }}</span
            >
          </dd>
          <dt>UTxOs</dt>
          <dd>{{ info.utxos }}</dd>
          <dt>Address</dt>
          <dd class="mono wrap" v-copy="info.address">{{ info.address }}</dd>
        </template>
        <dt v-else>Balance</dt>
        <dd v-if="!info" class="dim">not read yet</dd>
        <template v-if="host.session.backend === 'cip30'">
          <dt>Key hash</dt>
          <dd><Mono :v="host.session.vkh" /></dd>
        </template>
        <template v-else>
          <dt>Delegation</dt>
          <dd>{{ wv.has_delegation ? "set" : "none" }}</dd>
        </template>
      </dl>
      <div class="row">
        <button class="small" @click="refreshWalletInfo">
          <Icon name="refresh" /><span class="lbl">Refresh balance</span>
        </button>
        <span v-if="host.walletInfoAt" class="dim"
          >as of {{ host.walletInfoAt }}</span
        >
      </div>
      <div class="row">
        <button class="primary" @click="open('send')">
          <Icon name="send" /><span class="lbl">Send…</span>
        </button>
        <button @click="open('ref')">
          <Icon name="upload" /><span class="lbl">Reference script…</span>
        </button>
      </div>
    </template>

    <template v-if="hasKey">
      <h3>Embedded key</h3>
      <div class="row">
        <button @click="open('key')">
          <Icon name="key" /><span class="lbl">Manage key…</span>
        </button>
        <button class="small" @click="reveal">
          <Icon name="eye" /><span class="lbl">Reveal key</span>
        </button>
        <button
          class="small"
          @click="download('subbit-wallet.json', store.walletExportJson())"
        >
          <Icon name="download" /><span class="lbl">Export key</span>
        </button>
      </div>
    </template>
  </Card>
</template>
