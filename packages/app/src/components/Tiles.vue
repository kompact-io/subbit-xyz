<script setup>
// A choice between a few options, as tiles. Use with v-model.
defineProps({ options: Array, modelValue: String }); // [{ value, title, blurb, disabled }]
defineEmits(["update:modelValue"]);
</script>
<template>
  <div class="tiles">
    <button
      v-for="o in options"
      :key="o.value"
      class="tile"
      :class="{ on: modelValue === o.value }"
      :data-kind="o.value"
      :aria-pressed="modelValue === o.value"
      :disabled="o.disabled"
      @click="$emit('update:modelValue', o.value)"
    >
      <b>{{ o.title }}</b>
      <small v-if="o.blurb">{{ o.blurb }}</small>
    </button>
  </div>
</template>
