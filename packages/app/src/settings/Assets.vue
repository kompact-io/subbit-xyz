<script setup>
import Help from "../components/Help.vue";
import { computed, ref } from "vue";
import { store, view, run, J, short } from "../engine.js";
import Items from "../components/Items.vue";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

const classes = view((s) => J(s.assetsJson()));
const editing = ref(false);
const symbol = ref("");
const decimals = ref("");
const kind = ref("");
const hash = ref("");
const name = ref("");

const steps = computed(() => [
  {
    key: "asset",
    title: "Asset class",
    ok: !!symbol.value.trim() && !!kind.value,
  },
  ...(kind.value === "token"
    ? [{ key: "token", title: "Token", ok: !!hash.value.trim() }]
    : []),
]);
const kinds = [
  { value: "lovelace", title: "Lovelace", blurb: "Override how ₳ is shown." },
  {
    value: "token",
    title: "Native token",
    blurb: "Identified by policy hash and asset name.",
  },
];
const assetText = (a) =>
  a === "Lovelace" ? "lovelace" : `${short(a.Native.hash)}.${a.Native.name}`;
const text = (c) =>
  `${c.symbol} · ${c.decimals}dp · ${assetText(c.asset)} · e.g. ${store.value.amountText(JSON.stringify(c.asset), 12345678n)}`;
const save = () => {
  const asset =
    kind.value === "token"
      ? { Native: { hash: hash.value.trim(), name: name.value.trim() } }
      : "Lovelace";
  store.value.assetsSet(
    JSON.stringify(asset),
    symbol.value,
    Number(decimals.value) || 0,
  );
  symbol.value = decimals.value = kind.value = hash.value = name.value = "";
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    title="Add asset class"
    :steps="steps"
    finish-label="Add"
    :finish="save"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #asset>
      <Help>How an asset is shown: a symbol and decimal places.</Help>
      <label
        >Symbol <input v-model="symbol" placeholder="symbol (usd, ada…)"
      /></label>
      <label
        >Decimals <input v-model="decimals" placeholder="decimals"
      /></label>
      <Tiles v-model="kind" :options="kinds" />
    </template>
    <template #token>
      <label
        >Policy hash <input v-model="hash" placeholder="asset hash"
      /></label>
      <label
        >Asset name <input v-model="name" placeholder="asset name, hex"
      /></label>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Asset classes
      <Info
        text="How an asset is displayed: its symbol and decimal places. Amounts can be typed with the symbol, e.g. 5 ₳. Lovelace is ₳ with 6 decimals by default."
      />
    </h2>
    <Items
      :list="classes"
      warn="Amounts of this asset are shown in base units again."
      :text="text"
      @remove="(c) => run(() => store.assetsRemove(JSON.stringify(c.asset)))"
    />
    <div class="row">
      <button @click="editing = true">
        <Icon name="plus" /><span class="lbl">Add asset class…</span>
      </button>
    </div>
  </section>
</template>
