<script setup>
// Tx rows (the engine's `TxRow`): each tx's id links to its page; `steps`
// shows what it carried. Shared by the Tx tab and the channel page.
import { nav, short } from "../engine.js";
defineProps({
  rows: { type: Array, required: true },
  steps: { type: Boolean, default: true },
});
const open = (id) => {
  nav.tx = id;
  nav.tab = "tx";
};
</script>

<template>
  <ul class="txs">
    <li v-for="t in rows" :key="t.id" :data-stage="t.stage">
      <button type="button" class="link mono" :title="t.id" @click="open(t.id)">
        {{ short(t.id) }}
      </button>
      <span :class="{ err: t.stage === 'refused' }">{{ t.state_text }}</span>
      <span v-if="t.progress_text" class="dim">· {{ t.progress_text }}</span>
      <span v-if="t.at_text" class="dim">· {{ t.at_text }}</span>
      <span v-if="t.message" class="err">· {{ t.message }}</span>
      <template v-if="steps">
        <span v-for="(s, i) in t.steps" :key="i" class="dim step-line">
          {{ s.step }} {{ s.amount_text ?? "" }} on {{ short(s.keytag) }}
        </span>
      </template>
    </li>
  </ul>
</template>
