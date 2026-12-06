<script setup>
import { ref } from "vue";
import { nav, store, run, note } from "../engine.js";
import Modal from "../components/Modal.vue";

const row = nav.dialog.row;
const amount = ref("");
const err = ref("");
const go = (fn) => run(fn, (m) => (err.value = m));
const close = () => (nav.dialog = null);
const queueTopUp = () => {
  if (!amount.value.trim()) throw new Error("enter a top-up amount first");
  const n = store.value.parseChannelAmount(row.keytag, amount.value);
  if (n === 0n) throw new Error("top-up must be more than zero");
  // digits as text: a u64 can exceed a JS number
  const replaced = store.value.queueWant(row.keytag, `{"Add":{"amount":${n}}}`);
  note(replaced ? `queued Add (replaced ${replaced})` : "queued Add");
  close();
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Modal title="Top up" @close="close">
    <label
      >Amount
      <input v-model="amount" placeholder="top-up: 5 ₳ or base units" />
    </label>
    <p v-if="err" class="err">{{ err }}</p>
    <div class="row">
      <button @click="close">Cancel</button>
      <button class="primary" @click="go(queueTopUp)">Queue top-up</button>
    </div>
  </Modal>
</template>
