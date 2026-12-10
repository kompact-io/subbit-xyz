<script setup>
import Help from "../components/Help.vue";
import { computed, ref } from "vue";
import {
  host,
  prefs,
  setLastRefresh,
  store,
  view,
  note,
  J,
  disconnectWallet,
  attachSync,
} from "../engine.js";
import Wizard from "../components/Wizard.vue";
import { health, probeAll } from "../health.js";

const cfg = view((s) => J(s.configJson()));
const networks = computed(() =>
  cfg.value.devnet
    ? ["testnet_42", "preprod", "mainnet", "preview"]
    : ["preprod", "mainnet", "preview"],
);
const editing = ref(false);
const url = ref("");
const indexUrl = ref("");
const net = ref("");
const edit = () => {
  url.value = cfg.value.floe_url;
  indexUrl.value = cfg.value.index_url;
  net.value = cfg.value.network;
  editing.value = true;
};
const steps = computed(() => [
  { key: "floe", title: "Floe", ok: !!url.value.trim() },
]);
const save = () => {
  const changed = net.value !== cfg.value.network;
  store.value.configSetFloe(url.value.trim(), net.value);
  store.value.configSetIndex(indexUrl.value.trim());
  if (changed && host.session?.backend === "cip30") {
    disconnectWallet();
    note("network changed: wallet disconnected");
  }
  host.fetched = false;
  setLastRefresh(null);
  attachSync(); // whatever the sync service kept for the new setup
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    title="Edit connections"
    :steps="steps"
    :finish="save"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #floe>
      <label
        >Floe URL <input v-model="url" placeholder="https://floe.example.com"
      /></label>
      <Help>
        <template #title
          ><label
            >Index URL
            <input
              v-model="indexUrl"
              placeholder="https://index.example.com" /></label
        ></template>
        Index URL: leave empty to compute from Floe directly.
      </Help>
      <Help>
        <template #title
          ><label
            >Network
            <select v-model="net">
              <option v-for="n in networks" :key="n" :value="n">
                {{ n }}
              </option>
            </select>
          </label></template
        >
        Floe doesn't report its network, so say it here.
      </Help>
      <p v-if="net !== cfg.network" class="dim">
        Changing network disconnects a browser wallet.
      </p>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Connections
      <Info
        text="Where this console reads the chain from (Floe, and optionally subbit-index), the network, and how often it checks they answer."
      />
    </h2>
    <dl class="kv">
      <dt>URL</dt>
      <dd>{{ cfg.floe_url || "not set" }}</dd>
      <dt>Index URL</dt>
      <dd>{{ cfg.index_url || "not set (computed from Floe)" }}</dd>
      <dt>Network</dt>
      <dd>{{ cfg.network }}</dd>
    </dl>
    <div class="row">
      <button @click="edit">
        <Icon name="edit" /><span class="lbl">Edit</span>
      </button>
    </div>
    <h3>Status checks</h3>
    <dl class="kv">
      <dt>Floe</dt>
      <dd>
        {{ health.floe.state
        }}<template v-if="health.floe.msg"> — {{ health.floe.msg }}</template>
      </dd>
      <dt>Index</dt>
      <dd>
        {{ health.index.state
        }}<template v-if="health.index.msg"> — {{ health.index.msg }}</template>
      </dd>
    </dl>
    <label class="check"
      ><input type="checkbox" v-model="prefs.probeOnStart" /> check on
      startup</label
    >
    <Help>
      <template #title
        ><label
          >Check every
          <input
            type="number"
            min="0"
            max="1440"
            :value="prefs.probeEveryMin"
            @change="
              prefs.probeEveryMin = Math.max(
                0,
                Math.min(1440, Math.round(Number($event.target.value) || 0)),
              )
            "
          />
          minutes</label
        ></template
      >

      Connections are not polled while they work: every real request (a sync, a
      terms fetch, a wallet read) updates the icons in the header. A failure is
      re-checked after 10 s, 30 s, 1 m, then every 5 m until it answers again.
      The timer (0 = off) adds a check of every connection at that interval,
      only while this tab is visible. The wallet and providers are checked the
      same way.
    </Help>
    <div class="row">
      <button class="small" @click="probeAll">
        <Icon name="refresh" /><span class="lbl">Check now</span>
      </button>
    </div>
  </section>
</template>
