<script setup>
// A small (i): hover shows the text as a tooltip; tap/click pins it open
// (touch has no hover).
import { ref } from "vue";
import Icon from "./Icon.vue";
defineProps({ text: String });
const open = ref(false);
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
      <Icon name="info" />
    </button>
    <small v-if="open" class="tip" role="note">{{ text }}</small>
  </span>
</template>
