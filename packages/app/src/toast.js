// The one place transient feedback goes. Everything the app says in passing
// ("queued Add", "Copied", an error from Floe) is a toast; anything that must
// stay until dealt with is a banner or an inline message instead.
//
//   toast("queued Add")                       // info, fades after a few seconds
//   toast("Copied", "success")                // success, a little shorter
//   toast("Floe said no", "error")            // error: stays longest, announced as an alert
//
// A message already showing is not stacked again: it gets a count and its
// clock restarts. At most MAX show at once; the oldest makes way.
import { reactive, shallowRef } from "vue";

export const MAX = 4;
export const TTL = { info: 3500, success: 2200, error: 9000 };

export const toasts = reactive([]); // { id, text, kind, count }
let next = 1;

export function toast(text, kind = "info") {
  const same = toasts.find((t) => t.text === text && t.kind === kind);
  if (same) {
    same.count++;
    same.nonce++; // restarts its timer (see Toasts.vue)
    return same.id;
  }
  const t = { id: next++, text, kind, count: 1, nonce: 0 };
  toasts.push(t);
  while (toasts.length > MAX) toasts.shift();
  return t.id;
}

export function dismiss(id) {
  const i = toasts.findIndex((t) => t.id === id);
  if (i >= 0) toasts.splice(i, 1);
}

export const clear = () => toasts.splice(0, toasts.length);

// Where the toast stack renders: the open modal dialog, if any, else the page.
// A modal dialog makes everything outside it inert (and covers it), so toasts
// raised while one is open must live inside it. `Modal.vue` sets this.
export const toastHost = shallowRef(null);
