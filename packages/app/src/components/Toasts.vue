<script setup>
// The toast stack. One live region for the lot: polite, with error toasts
// promoted to alerts. A toast's clock pauses while the pointer or keyboard
// focus is on it, so there is time to read (or select) it.
import { onBeforeUnmount, watch } from "vue";
import { TTL, dismiss, toasts, toastHost } from "../toast.js";
import Icon from "./Icon.vue";

const timers = new Map(); // id -> { handle, left, started }

function start(t, ms = TTL[t.kind]) {
  stop(t.id);
  timers.set(t.id, {
    handle: setTimeout(() => dismiss(t.id), ms),
    left: ms,
    started: Date.now(),
  });
}
function stop(id) {
  const x = timers.get(id);
  if (x) clearTimeout(x.handle);
  timers.delete(id);
}
const pause = (t) => {
  const x = timers.get(t.id);
  if (!x) return;
  clearTimeout(x.handle);
  x.left -= Date.now() - x.started;
  x.paused = true;
};
const resume = (t) => {
  const x = timers.get(t.id);
  if (x?.paused) start(t, Math.max(x.left, 1200));
};

// (Re)start a toast's clock when it appears, or when it repeats.
watch(
  () => toasts.map((t) => `${t.id}:${t.nonce}`),
  () => {
    for (const t of toasts) {
      const x = timers.get(t.id);
      if (!x || x.nonce !== t.nonce) {
        start(t);
        timers.get(t.id).nonce = t.nonce;
      }
    }
    for (const id of [...timers.keys()])
      if (!toasts.some((t) => t.id === id)) stop(id);
  },
  { flush: "post" },
);
onBeforeUnmount(() => [...timers.keys()].forEach(stop));
</script>

<template>
  <!-- Inside the open modal dialog, if any: outside it would be inert and covered. -->
  <Teleport :to="toastHost || 'body'">
    <div
      class="toasts"
      role="region"
      aria-label="Notifications"
      aria-live="polite"
    >
      <TransitionGroup name="toast">
        <div
          v-for="t in toasts"
          :key="t.id"
          class="toast"
          :class="t.kind"
          :role="t.kind === 'error' ? 'alert' : 'status'"
          @mouseenter="pause(t)"
          @mouseleave="resume(t)"
          @focusin="pause(t)"
          @focusout="resume(t)"
        >
          <span class="msg">{{ t.text }}</span>
          <span v-if="t.count > 1" class="count" :title="`${t.count} times`"
            >×{{ t.count }}</span
          >
          <button
            class="close"
            type="button"
            aria-label="Dismiss"
            title="Dismiss"
            @click="dismiss(t.id)"
          >
            <Icon name="x" />
          </button>
        </div>
      </TransitionGroup>
    </div>
  </Teleport>
</template>
