<script setup>
// A native <dialog>, open for as long as it is mounted. The browser traps
// focus and closes it on Escape; we focus the first field and let Enter submit.
import { onBeforeUnmount, onMounted, ref } from "vue";
import { enterSubmits, focusFirst } from "../focus.js";
import { toastHost } from "../toast.js";
// `label` names the dialog for screen readers when it shows no title.
defineProps({ title: String, label: String });
const emit = defineEmits(["close"]);
const el = ref(null);
onMounted(() => {
  el.value.showModal();
  toastHost.value = el.value; // notifications render inside the dialog
  focusFirst(el.value);
});
onBeforeUnmount(() => {
  if (toastHost.value === el.value) toastHost.value = null;
});
</script>
<template>
  <dialog
    ref="el"
    :aria-label="label || title"
    @close="emit('close')"
    @click.self="emit('close')"
    @keydown.enter="enterSubmits($event, el)"
  >
    <h2>{{ title }}<slot name="title" /></h2>
    <slot />
  </dialog>
</template>
