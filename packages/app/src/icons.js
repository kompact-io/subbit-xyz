// "Icons only": one switch for the whole app. Every button that pairs an icon
// with a text label puts the text in `<span class="lbl">`; with the mode on,
// the root carries `data-icons="only"` (style.css hides every `.lbl`) and this
// gives those buttons their name back as `aria-label` and `title`, so nothing
// becomes anonymous to screen readers or on hover.
import { watch } from "vue";

const AUTO = "data-auto-label";
let observer = null;
let queued = false;

const label = () => {
  queued = false;
  for (const b of document.querySelectorAll(
    "button:not([aria-label]):has(.lbl)",
  )) {
    const text = b.querySelector(".lbl").textContent.trim();
    if (!text) continue;
    b.setAttribute("aria-label", text);
    b.setAttribute(AUTO, "");
    if (!b.title) b.title = text;
  }
};
const unlabel = () => {
  for (const b of document.querySelectorAll(`[${AUTO}]`)) {
    b.removeAttribute("aria-label");
    if (b.title === b.textContent.trim()) b.removeAttribute("title");
    b.removeAttribute(AUTO);
  }
};

export function startIcons(prefs) {
  watch(
    () => prefs.iconsOnly,
    (on) => {
      if (on) document.documentElement.dataset.icons = "only";
      else delete document.documentElement.dataset.icons;
      observer?.disconnect();
      observer = null;
      if (!on) return unlabel();
      label();
      observer = new MutationObserver(() => {
        if (queued) return;
        queued = true;
        requestAnimationFrame(label);
      });
      observer.observe(document.body, { childList: true, subtree: true });
    },
    { immediate: true },
  );
}
