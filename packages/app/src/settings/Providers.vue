<script setup>
import { computed, ref } from "vue";
import { store, view, run, J } from "../engine.js";
import Items from "../components/Items.vue";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

const providers = view((s) => J(s.providersRowsJson()));
const classes = view((s) => J(s.assetsJson()));
const editing = ref(false);
const label = ref("");
const url = ref("");
const how = ref("");
const vkh = ref("");
const asset = ref("");
const close = ref("");
const depth = ref("");

const steps = computed(() => [
  {
    key: "who",
    title: "Provider",
    ok: !!label.value.trim() && !!url.value.trim() && !!how.value,
  },
  ...(how.value === "manual"
    ? [{ key: "manual", title: "Enter terms", ok: !!vkh.value.trim() }]
    : []),
]);
const hows = [
  {
    value: "fetch",
    title: "Fetch from the provider",
    blurb: "Ask the provider's URL for its terms.",
  },
  {
    value: "manual",
    title: "Enter by hand",
    blurb: "Provider key, asset, close period.",
  },
  { value: "later", title: "Save the URL only", blurb: "Fetch terms later." },
];
const text = (p) =>
  `${p.label}: ${p.base_url} (${p.has_terms ? "terms known" + (p.fetched_text ? `, fetched ${p.fetched_text}` : "") : "no terms"})`;
const save = async () => {
  const l = label.value.trim();
  const u = url.value.trim();
  if (how.value === "fetch") await store.value.providersFetch(l, u);
  else if (how.value === "later") store.value.providersSetUrl(l, u);
  else {
    const manual = {
      provider: vkh.value.trim(),
      close_period_secs: Number(close.value) || 900,
      confirmation_depth: Number(depth.value) || 10,
    };
    if (asset.value) manual.asset = J(asset.value);
    store.value.providersSetManual(l, u, JSON.stringify(manual));
  }
  label.value =
    url.value =
    how.value =
    vkh.value =
    asset.value =
    close.value =
    depth.value =
      "";
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    title="Add provider"
    :steps="steps"
    finish-label="Add"
    :finish="save"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #who>
      <label>Label <input v-model="label" placeholder="label" /></label>
      <label
        >URL <input v-model="url" placeholder="https://provider.example.com"
      /></label>
      <h3>Terms</h3>
      <Tiles v-model="how" :options="hows" />
    </template>

    <template #manual>
      <label
        >Provider key hash
        <input v-model="vkh" placeholder="provider vkh (28-byte hex)"
      /></label>
      <label
        >Asset
        <select v-model="asset">
          <option value="">lovelace</option>
          <option
            v-for="c in classes"
            :key="JSON.stringify(c.asset)"
            :value="JSON.stringify(c.asset)"
          >
            {{ c.symbol }}
          </option>
        </select>
      </label>
      <label
        >Close period (secs)
        <input v-model="close" placeholder="close period, secs (900)"
      /></label>
      <label
        >Confirmation depth
        <input v-model="depth" placeholder="confirmation depth (10)"
      /></label>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Providers
      <Info
        text="Providers whose terms (asset, close period, confirmation depth) are used when you open channels."
      />
    </h2>
    <Items
      :list="providers"
      warn="Its terms are forgotten, so you can no longer open channels with it until you add it again."
      :text="text"
      @remove="(p) => run(() => store.providersRemove(p.label))"
    >
      <template #default="{ item }">
        <button
          class="small"
          @click="run(() => store.providersFetch(item.label, item.base_url))"
        >
          <Icon name="refresh" /><span class="lbl">Refetch</span>
        </button>
      </template>
    </Items>
    <div class="row">
      <button @click="editing = true">
        <Icon name="plus" /><span class="lbl">Add provider…</span>
      </button>
    </div>
  </section>
</template>
