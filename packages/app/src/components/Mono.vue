<script setup>
import { short } from "../engine.js";
import { copyText, pop } from "../copy.js";
// A hash or label, shortened for reading. A click copies `copy` when given
// (the key behind a label), else what is shown; hovering shows what is copied.
const props = defineProps({
  v: { type: String, default: "" },
  copy: { type: String, default: "" },
});
const value = () => props.copy || props.v;
const click = (e) => {
  pop(e.currentTarget);
  copyText(value());
};
</script>
<template>
  <button
    type="button"
    class="mono copy"
    :title="value() + ' (click to copy)'"
    @click="click"
  >
    {{ short(v) }}
  </button>
</template>
