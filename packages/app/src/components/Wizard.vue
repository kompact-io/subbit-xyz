<script setup>
// A multi-page edit form. The parent passes the *current* list of steps
// (so a choice on one page can add or drop later pages: branching), one
// slot per step key, and `finish` -- run on the last page's button.
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { enterSubmits, focusFirst } from "../focus.js";
import { run } from "../engine.js";

const props = defineProps({
  title: String,
  steps: Array, // [{ key, title, ok, optional? }]  ok: may the user leave this page forward?
  finish: Function, // async; throws to show an error and stay
  finishLabel: { type: String, default: "Save" },
  // Incomplete is fine: a step may be `optional` (Next becomes Skip while it is
  // empty), and `earlyLabel` adds a button on every later page that finishes
  // now, with whatever has been filled in so far.
  earlyLabel: String,
  cancelable: { type: Boolean, default: true },
});
const emit = defineEmits(["done", "cancel"]);

const i = ref(0);
const root = ref(null);
const err = ref("");
const n = computed(() => props.steps.length);
const step = computed(() => props.steps[Math.min(i.value, n.value - 1)]);
const last = computed(() => i.value >= n.value - 1);
watch(n, () => (i.value = Math.min(i.value, n.value - 1)));
// Each page starts with focus on its first field.
onMounted(() => focusFirst(root.value));
watch(i, async () => {
  await nextTick();
  focusFirst(root.value);
});

const next = () => ((err.value = ""), i.value++);
const back = () => ((err.value = ""), i.value--);
const go = async () => {
  if (await run(props.finish, (m) => (err.value = m))) emit("done");
};
</script>

<template>
  <section
    ref="root"
    class="wizard"
    role="group"
    :aria-label="title"
    @keydown.enter="enterSubmits($event, root)"
  >
    <h2>{{ title }}</h2>
    <p v-if="n > 1" class="dim steps" aria-live="polite">
      Step {{ i + 1 }} of {{ n }}: {{ step.title }}
    </p>
    <slot :name="step.key" />
    <p v-if="err" class="err" role="alert">{{ err }}</p>
    <div class="row">
      <button v-if="cancelable" @click="emit('cancel')">Cancel</button>
      <button v-if="i > 0" @click="back">Back</button>
      <button v-if="earlyLabel && i > 0 && !last" @click="go">
        {{ earlyLabel }}
      </button>
      <button
        v-if="!last"
        class="primary"
        :disabled="!step.ok && !step.optional"
        @click="next"
      >
        {{ step.ok || !step.optional ? "Next" : "Skip" }}
      </button>
      <button
        v-else
        class="primary"
        :disabled="!step.ok && !step.optional"
        @click="go"
      >
        {{ finishLabel }}
      </button>
    </div>
  </section>
</template>
