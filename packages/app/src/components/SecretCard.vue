<script setup>
// A secret shown once -- a fresh or revealed key. Scrolls into view when it
// appears: the button that revealed it can be far below.
import { nextTick, ref, watch } from "vue";
import { secret } from "../engine.js";
const el = ref(null);
watch(secret, async (v) => {
  if (!v) return;
  await nextTick();
  el.value?.scrollIntoView({ block: "start" });
});
</script>
<template>
  <section ref="el" v-if="secret">
    <h2>Key: {{ secret.what }}</h2>
    <p class="dim">Shown once. Save it now.</p>
    <pre v-copy="secret.hex">{{ secret.hex }}</pre>
    <button @click="secret = null">Done</button>
  </section>
</template>
