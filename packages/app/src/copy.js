// Click-to-copy. Hashes, keys and addresses are things people paste
// elsewhere, so they copy on click: the full value goes to the clipboard, the
// element gives a small "pop", and a "Copied" toast confirms it.
//
//   <span v-copy="fullValue">short…value</span>
import { toast } from "./toast.js";

export async function copyText(text) {
  try {
    if (navigator.clipboard?.writeText)
      await navigator.clipboard.writeText(text);
    else legacyCopy(text);
    toast("Copied", "success");
    return true;
  } catch {
    try {
      legacyCopy(text); // e.g. a browser that refuses the async API here
      toast("Copied", "success");
      return true;
    } catch {
      toast("Could not copy", "error");
      return false;
    }
  }
}

function legacyCopy(text) {
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.setAttribute("readonly", "");
  ta.style.cssText = "position:fixed;top:0;left:0;opacity:0";
  document.body.append(ta);
  ta.select();
  const ok = document.execCommand("copy");
  ta.remove();
  if (!ok) throw new Error("copy refused");
}

// The little animation: a class that is re-triggered on every click.
export function pop(el) {
  el.classList.remove("copied");
  void el.offsetWidth; // restart the animation if it is already running
  el.classList.add("copied");
  clearTimeout(el._copiedTimer);
  el._copiedTimer = setTimeout(() => el.classList.remove("copied"), 700);
}

const attach = (el, value) => {
  el._copyValue = value;
  if (el._copyBound) return;
  el._copyBound = true;
  el.classList.add("copy");
  el.title = el.title || "Click to copy";
  if (!el.matches("button, a, input")) {
    el.setAttribute("role", "button");
    el.tabIndex = 0;
  }
  const go = (e) => {
    if (e.type === "keydown" && e.key !== "Enter" && e.key !== " ") return;
    e.preventDefault();
    e.stopPropagation();
    pop(el);
    copyText(String(el._copyValue));
  };
  el.addEventListener("click", go);
  el.addEventListener("keydown", go);
};

export const vCopy = {
  mounted: (el, b) => attach(el, b.value),
  updated: (el, b) => (el._copyValue = b.value),
};
