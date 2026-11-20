<script setup>
import { computed, ref } from "vue";
import { host, store, view, note, J, disconnectWallet } from "../engine.js";
import Wizard from "../components/Wizard.vue";

const cfg = view((s) => J(s.configJson()));
const editing = ref(false);
const url = ref("");
const net = ref("");
const edit = () => {
  url.value = cfg.value.floe_url;
  net.value = cfg.value.network;
  editing.value = true;
};
const steps = computed(() => [
  { key: "floe", title: "Floe", ok: !!url.value.trim() },
]);
const save = () => {
  const changed = net.value !== cfg.value.network;
  store.value.configSetFloe(url.value.trim(), net.value);
  if (changed && host.session?.backend === "cip30") {
    disconnectWallet();
    note("network changed: wallet disconnected");
  }
  host.fetched = false;
  host.lastRefresh = null;
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    title="Edit Floe"
    :steps="steps"
    :finish="save"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #floe>
      <label
        >Floe URL <input v-model="url" placeholder="https://floe.example.com"
      /></label>
      <p class="dim">Floe doesn't report its network, so say it here.</p>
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
      <p v-if="net !== cfg.network" class="dim">
        Changing network disconnects a browser wallet.
      </p>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Floe
      <Info
        text="The Floe server this console reads chain state from, and which Cardano network it serves."
      />
    </h2>
    <dl class="kv">
      <dt>URL</dt>
      <dd>{{ cfg.floe_url || "not set" }}</dd>
      <dt>Network</dt>
      <dd>{{ cfg.network }}</dd>
    </dl>
    <div class="row">
      <button @click="edit">
        <Icon name="edit" /><span class="lbl">Edit</span>
      </button>
    </div>
  </section>
</template>
