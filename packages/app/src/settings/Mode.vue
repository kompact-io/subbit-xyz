<script setup>
import { computed, ref } from "vue";
import { store, view, J } from "../engine.js";
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

// One page: nothing here depends on an earlier answer, so it is not a
// multi-page form.
const cfg = view((s) => J(s.configJson()));
const editing = ref(false);
const choice = ref("");
const edit = () => {
  choice.value = cfg.value.provider_mode ? "provider" : "consumer";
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
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Mode
      <Info
        text="Your role: consumer, or also provider. How things are shown is under Display."
      />
    </h2>
    <dl class="kv">
      <dt>Role</dt>
      <dd>{{ cfg.provider_mode ? "provider" : "consumer" }}</dd>
    </dl>
    <div class="row">
      <button @click="edit">
        <Icon name="edit" /><span class="lbl">Edit</span>
      </button>
    </div>
  </section>
</template>
