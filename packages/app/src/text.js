// t(key, args?): the app's help messages and prose, from the table in
// ./text/en.js (keys follow the screens). Whitespace is collapsed, so the
// table may wrap its strings. Throws on an unknown key, so a typo fails the
// e2e. Another language: a sibling file with the same keys, and point `table`
// at it. Check usage: `node test/text-keys.mjs` (unused or unknown keys).
import en from "./text/en.js";

const table = en;

export const t = (key, args) => {
  let v = table;
  for (const k of key.split(".")) v = v?.[k];
  if (v === undefined || (typeof v === "object" && v !== null))
    throw new Error(`unknown text key: ${key}`);
  const s = typeof v === "function" ? v(args) : v;
  return s.replace(/\s+/g, " ").trim();
};
