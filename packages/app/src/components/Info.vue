<script setup>
// A small (?): its text shown next to it while help is expanded (the
// default), else on hover (tooltip) or tap.
import { ref, watch } from "vue";
import { prefs } from "../engine.js";
import Icon from "./Icon.vue";
defineProps({ text: String });
// Open by default while help is expanded (Settings → Display).
const open = ref(prefs.expandHelp);
watch(
  () => prefs.expandHelp,
  (v) => (open.value = v),
);
</script>
<template>
  <span class="info">
    <button
      type="button"
      class="info-btn"
      :title="text"
      :aria-label="'About this: ' + text"
      :aria-expanded="open"
      @click.stop="open = !open"
    >
      <Icon name="help" />
    </button>
    <small v-if="open" class="tip" role="note">{{ text }}</small>
  </span>
</template>
