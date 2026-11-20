<script setup>
import { short } from "../engine.js";
import { copyText, pop } from "../copy.js";
// A hash (or label) shortened for reading; the whole value on hover, and on click it is copied.
const props = defineProps({ v: { type: String, default: "" } });
const click = (e) => {
  pop(e.currentTarget);
  copyText(props.v);
};
</script>
<template>
  <button
    type="button"
    class="mono copy"
    :title="v + ' (click to copy)'"
    @click="click"
  >
    {{ short(v) }}
  </button>
</template>
