// Keyboard helpers for forms: where focus lands, and what Enter does.

const FIELD = "input:not([type=checkbox]):not([type=file]), select, textarea";

// Focus the first text field; failing that a choice tile or the primary button.
export const focusFirst = (root) =>
  (
    root?.querySelector(FIELD) ??
    root?.querySelector(
      "button.tile:not(:disabled), button.primary:not(:disabled)",
    )
  )?.focus();

// Enter in a single-line field presses the form's primary button, if enabled.
export function enterSubmits(e, root) {
  const t = e.target;
  if (
    t.tagName !== "INPUT" ||
    ["checkbox", "radio", "file", "button"].includes(t.type)
  )
    return;
  const b = root.querySelector("button.primary:not(:disabled)");
  if (b) {
    e.preventDefault();
    b.click();
  }
}
