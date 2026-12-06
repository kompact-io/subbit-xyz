<script setup>
// First run, no store at all: this is the whole app until it is done. It
// starts by asking whether to import an existing store or start new, and
// any setup may be left incomplete -- every field after the Floe is optional
// and just stays unset (the Getting started
// checklist picks them up).
import { computed, ref } from "vue";
import {
  JsConsole,
  host,
  store,
  view,
  note,
  J,
  entropy,
  secret,
  replaceStore,
  goSettings,
  ensurePersistence,
  fetchProvider,
} from "../engine.js";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

const cfg = view((s) => J(s.configJson()));
const start = ref("");
const file = ref(null);
const url = ref(cfg.value.floe_url);
const net = ref(cfg.value.network);
const role = ref("consumer");
const pLabel = ref("");
const pUrl = ref("");
const wallet = ref("later");
const walletHex = ref("");

const steps = computed(() => {
  if (start.value === "import")
    return [
      { key: "start", title: "Welcome", ok: true },
      { key: "file", title: "Choose your file", ok: !!file.value },
    ];
  return [
    { key: "start", title: "Welcome", ok: !!start.value },
    {
      key: "setup",
      title: "Set up",
      ok:
        !!url.value.trim() &&
        (wallet.value !== "import" || !!walletHex.value.trim()),
    },
  ];
});

const starts = [
  {
    value: "new",
    title: "Start new",
    blurb: "Set up a fresh console. You can skip anything and finish later.",
  },
  {
    value: "import",
    title: "Import existing",
    blurb: "Restore a file made by Export in Settings → Data.",
  },
];
const roles = [
  {
    value: "consumer",
    title: "Consumer",
    blurb: "Open, top up and close channels with providers.",
  },
  {
    value: "provider",
    title: "Provider",
    blurb: "Also claim what consumers owe you.",
  },
];
const wallets = [
  {
    value: "later",
    title: "Decide later",
    blurb: "Connect a browser wallet or make a key in Settings → Wallet.",
  },
  {
    value: "generate",
    title: "Generate a key",
    blurb:
      "An embedded key kept in this browser. Shown once for you to back up.",
  },
  {
    value: "import",
    title: "Import a key",
    blurb: "A key you already have, as hex.",
  },
];

const finish = async () => {
  if (start.value === "import") {
    replaceStore(new JsConsole(await file.value.text()));
    note("imported");
  } else {
    const s = store.value;
    s.configSetFloe(url.value.trim(), net.value);
    s.configSetProviderMode(role.value === "provider");
    const l = pLabel.value.trim();
    const u = pUrl.value.trim();
    if (l && u) {
      // Terms are a bonus: if the provider is unreachable, keep the URL.
      try {
        await fetchProvider(l, u, s);
      } catch (e) {
        s.providersSetUrl(l, u);
        note(`saved ${l} without terms: ${e?.message ?? e}`, true);
      }
    }
    if (wallet.value === "generate")
      secret.value = {
        what: "embedded wallet",
        hex: s.walletGenerate(entropy(32)),
      };
    else if (wallet.value === "import") s.walletImport(walletHex.value.trim());
  }
  // Ask the browser to keep this data (or warn that it cannot promise to).
  await ensurePersistence();
  host.firstRun = false;
  // A generated key is shown once, on the Wallet page.
  if (wallet.value === "generate" && start.value === "new")
    goSettings("wallet");
};
</script>

<template>
  <Wizard
    title="Welcome to the Subbit console"
    :steps="steps"
    finish-label="Finish"
    :cancelable="false"
    :finish="finish"
  >
    <template #start><Tiles v-model="start" :options="starts" /></template>
    <template #file>
      <p class="dim">
        A file made by Export, or by <code>subbit-console export</code>. It
        replaces nothing: there is nothing here yet.
      </p>
      <input
        type="file"
        accept="application/json,.json"
        @change="file = $event.target.files[0]"
      />
    </template>
    <template #setup>
      <h3>Floe</h3>
      <p class="dim">The Floe server this console reads chain state from.</p>
      <label
        >Floe URL <input v-model="url" placeholder="https://floe.example.com"
      /></label>
      <label
        >Network
        <select v-model="net">
          <option
            v-for="n in ['preprod', 'mainnet', 'preview']"
            :key="n"
            :value="n"
          >
            {{ n }}
          </option>
        </select>
      </label>
      <h3>Role</h3>
      <Tiles v-model="role" :options="roles" />
      <h3>A provider</h3>
      <p class="dim">
        Optional. A provider to open channels with; its terms are fetched when
        you finish.
      </p>
      <label>Label <input v-model="pLabel" placeholder="label" /></label>
      <label
        >URL <input v-model="pUrl" placeholder="https://provider.example.com"
      /></label>
      <h3>Wallet key</h3>
      <Tiles v-model="wallet" :options="wallets" />
      <label v-if="wallet === 'import'"
        >Key (hex) <input v-model="walletHex" placeholder="hex key to import"
      /></label>
    </template>
  </Wizard>
</template>
