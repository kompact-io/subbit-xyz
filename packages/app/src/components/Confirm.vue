<script setup>
import { onMounted, ref } from "vue";
import { pending, answer } from "../confirm.js";
import Modal from "./Modal.vue";
import Icon from "./Icon.vue";
const cancel = ref(null);
onMounted(() => cancel.value?.focus());
</script>
<template>
  <Modal v-if="pending.open" :title="pending.title" @close="answer(false)">
    <p v-if="pending.what" class="mono wrap">{{ pending.what }}</p>
    <p v-if="pending.warn" class="dim">{{ pending.warn }}</p>
    <div class="row">
      <button ref="cancel" @click="answer(false)">Cancel</button>
      <button
        :class="pending.danger ? 'danger' : 'primary'"
        data-confirm
        @click="answer(true)"
      >
        <Icon :name="pending.icon" /><span class="lbl">{{
          pending.label
        }}</span>
      </button>
    </div>
  </Modal>
</template>
