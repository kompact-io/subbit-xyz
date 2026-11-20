// "Are you sure?" for anything that removes something. `ask` resolves true or
// false; `<Confirm />` (mounted once in App.vue) shows the dialog. Cancel is
// the default, so Enter or a stray click never confirms.
import { reactive } from "vue";

export const pending = reactive({
  open: false,
  title: "",
  what: "",
  warn: "",
  label: "Remove",
  icon: "trash",
  danger: true,
  resolve: null,
});

export function ask({
  title,
  what = "",
  warn = "",
  label = "Remove",
  icon = "trash",
  danger = true,
}) {
  pending.resolve?.(false); // a second question cancels the first
  return new Promise((resolve) => {
    Object.assign(pending, {
      open: true,
      title,
      what,
      warn,
      label,
      icon,
      danger,
      resolve,
    });
  });
}

export function answer(yes) {
  const r = pending.resolve;
  pending.open = false;
  pending.resolve = null;
  r?.(yes);
}
