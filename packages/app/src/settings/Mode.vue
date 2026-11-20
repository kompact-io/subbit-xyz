<script setup>
import { computed, ref } from "vue";
import { store, view, prefs, J } from "../engine.js";
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

// One page: nothing here depends on an earlier answer, so it is not a
// multi-page form.
const cfg = view((s) => J(s.configJson()));
const editing = ref(false);
const choice = ref("");
const logs = ref(false);
const hideText = ref(false);
const edit = () => {
  choice.value = cfg.value.provider_mode ? "provider" : "consumer";
  logs.value = prefs.showLogs;
  hideText.value = prefs.iconsOnly;
  editing.value = true;
};
const steps = computed(() => [
  { key: "mode", title: "Mode", ok: !!choice.value },
]);
const options = [
  {
    value: "consumer",
    title: "Consumer",
    blurb: "Open, top up and close channels with providers.",
  },
  {
    value: "provider",
    title: "Provider",
    blurb:
      "Also adds a claim form to the Queue tab, to claim what consumers owe you.",
  },
];
const finish = () => {
  store.value.configSetProviderMode(choice.value === "provider");
  prefs.showLogs = logs.value;
  prefs.iconsOnly = hideText.value;
};
</script>

<template>
  <Wizard
    v-if="editing"
    title="Edit mode"
    :steps="steps"
    :finish="finish"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #mode>
      <h3>Role</h3>
      <Tiles v-model="choice" :options="options" />
      <h3>Display</h3>
      <label class="check"
        ><input type="checkbox" v-model="logs" /> show logs</label
      >
      <p class="dim">
        Adds a Log tab with a record of recent events. Off by default; messages
        still appear briefly as notifications.
      </p>
      <label class="check"
        ><input type="checkbox" v-model="hideText" /> icons only</label
      >
      <p class="dim">
        Hides the text next to every icon, in the navbar, Settings and buttons.
        The names stay available as tooltips and to screen readers.
      </p>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Mode
      <Info
        text="Your role, and how the app presents itself: whether the Log tab is shown and whether icons carry text."
      />
    </h2>
    <dl class="kv">
      <dt>Role</dt>
      <dd>{{ cfg.provider_mode ? "provider" : "consumer" }}</dd>
      <dt>Logs</dt>
      <dd>{{ prefs.showLogs ? "shown" : "hidden" }}</dd>
      <dt>Icons</dt>
      <dd>{{ prefs.iconsOnly ? "icons only" : "icons and text" }}</dd>
    </dl>
    <div class="row">
      <button @click="edit">
        <Icon name="edit" /><span class="lbl">Edit</span>
      </button>
    </div>
  </section>
</template>
