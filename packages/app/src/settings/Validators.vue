<script setup>
import { computed, ref } from "vue";
import { store, view, run, J } from "../engine.js";
import Items from "../components/Items.vue";
import Wizard from "../components/Wizard.vue";

const list = view((s) => J(s.whitelistJson()));
const editing = ref(false);
const hash = ref("");
const steps = computed(() => [
  { key: "hash", title: "Script hash", ok: !!hash.value.trim() },
]);
const add = () => {
  store.value.whitelistAdd(hash.value.trim());
  hash.value = "";
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    title="Add validator"
    :steps="steps"
    finish-label="Add"
    :finish="add"
    @done="editing = false"
    @cancel="editing = false"
  >
    <template #hash>
      <label
        >Script hash
        <input v-model="hash" placeholder="28-byte hex script hash"
      /></label>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Whitelisted validators
      <Info text="Validator script hashes this console recognises." />
    </h2>
    <Items
      :list="list"
      warn="Channels at this validator stop being fetched and listed. Nothing on chain changes."
      :text="(x) => x"
      :copy="(x) => x"
      @remove="(x) => run(() => store.whitelistRemove(x))"
    />
    <div class="row">
      <button @click="editing = true">
        <Icon name="plus" /><span class="lbl">Add validator…</span>
      </button>
    </div>
  </section>
</template>
