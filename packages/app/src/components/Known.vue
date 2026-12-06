<script setup>
// A value the engine may not know (it sends null): the value, or a greyed
// "unknown". Pass the value as `v`; the default slot, if any, renders it.
defineProps({ v: { default: null } });
</script>

<template>
  <span v-if="v == null" class="unknown">unknown</span>
  <slot v-else>{{ v }}</slot>
</template>
