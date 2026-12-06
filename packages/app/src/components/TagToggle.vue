<script setup>
// Flips how one channel's tag is shown (text <-> hex). The engine resolves
// the global default and the override; this only says which way to flip.
import { store, run } from "../engine.js";
import Icon from "./Icon.vue";
const props = defineProps({
  // a ChannelRow or ChannelDetail: keytag, is_tag_unicode, tag_overridden
  r: { type: Object, required: true },
});
const label = () =>
  (props.r.is_tag_unicode ? "Show as hex" : "Show as text (best effort)") +
  (props.r.tag_overridden
    ? " · this channel differs from the default (Settings → Mode)"
    : "");
</script>
<template>
  <button
    type="button"
    class="quiet"
    :class="{ set: r.tag_overridden }"
    :title="label()"
    :aria-label="label()"
    data-tag-toggle
    @click="run(() => store.channelSetTagUnicode(r.keytag, !r.is_tag_unicode))"
  >
    <Icon name="swap" />
  </button>
</template>
