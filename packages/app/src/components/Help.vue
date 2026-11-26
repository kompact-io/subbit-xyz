<script setup>
// Explanatory text behind a (?): shown by default for newcomers, folded for
// people who know the app (Settings → Display → expand help). Each (?)
// toggles its own text. With a `title` slot (the setting it explains), the
// (?) sits beside that title and the text goes under it.
import { ref, useSlots, watch } from "vue";
import { prefs } from "../engine.js";
import Icon from "./Icon.vue";
const open = ref(prefs.expandHelp);
watch(
  () => prefs.expandHelp,
  (v) => (open.value = v),
);
const slots = useSlots();
</script>
<template>
  <div class="help" :class="{ open, titled: !!slots.title }">
    <div class="help-head">
      <slot name="title" />
      <button
        type="button"
        class="info-btn"
        :aria-expanded="open"
        :aria-label="open ? 'Hide help' : 'Show help'"
        :title="open ? 'Hide help' : 'Help'"
        @click="open = !open"
      >
        <Icon name="help" />
      </button>
    </div>
    <p v-if="open" class="dim"><slot /></p>
  </div>
</template>
