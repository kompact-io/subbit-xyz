<script setup>
import Icon from "./Icon.vue";
import { ask } from "../confirm.js";
// One removable line per item. Removing always asks first.
// `copy`, if given, maps an item to what clicking its text copies (a hash, say).
// `warn` says what removing costs.
const props = defineProps({
  list: Array,
  text: Function,
  copy: Function,
  removable: { default: true },
  warn: String,
});
const emit = defineEmits(["remove"]);
const remove = async (it) => {
  if (
    await ask({ title: "Remove this?", what: props.text(it), warn: props.warn })
  )
    emit("remove", it);
};
</script>
<template>
  <p v-if="!list.length" class="dim">(none)</p>
  <ul v-else class="items">
    <li v-for="(it, i) in list" :key="i">
      <span v-if="copy" class="t" v-copy="copy(it)">{{ text(it) }}</span>
      <span v-else class="t">{{ text(it) }}</span>
      <slot :item="it" />
      <button v-if="removable" class="small" @click="remove(it)">
        <Icon name="x" /><span class="lbl">Remove</span>
      </button>
    </li>
  </ul>
</template>
