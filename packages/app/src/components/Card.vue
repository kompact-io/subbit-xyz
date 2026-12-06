<script setup>
import Info from "./Info.vue";
defineProps({ title: String, info: String });
</script>
<template>
  <section>
    <h2 v-if="title">{{ title }} <Info v-if="info" :text="info" /></h2>
    <slot />
  </section>
</template>
