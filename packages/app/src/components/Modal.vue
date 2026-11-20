<script setup>
// A native <dialog>, open for as long as it is mounted. The browser traps
// focus and closes it on Escape; we focus the first field and let Enter submit.
import { onMounted, ref } from "vue";
import { enterSubmits, focusFirst } from "../focus.js";
defineProps({ title: String });
const emit = defineEmits(["close"]);
const el = ref(null);
onMounted(() => {
  el.value.showModal();
  focusFirst(el.value);
});
</script>
<template>
  <dialog
    ref="el"
    :aria-label="title"
    @close="emit('close')"
    @click.self="emit('close')"
    @keydown.enter="enterSubmits($event, el)"
  >
    <h2>{{ title }}</h2>
    <slot />
  </dialog>
</template>
