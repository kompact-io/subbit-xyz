// Every key of src/text/en.js is used by a t("key") in src, and every t("key")
// names a key. Exits non-zero listing the offenders.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import en from "../src/text/en.js";

const src = new URL("../src", import.meta.url).pathname;
const files = (d) =>
  readdirSync(d, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory()
      ? e.name === "text"
        ? []
        : files(join(d, e.name))
      : /\.(vue|js)$/.test(e.name)
        ? [join(d, e.name)]
        : [],
  );
const leaves = (o, p = "") =>
  Object.entries(o).flatMap(([k, v]) =>
    typeof v === "object" ? leaves(v, `${p}${k}.`) : [`${p}${k}`],
  );

const defined = new Set(leaves(en));
const used = new Set();
for (const f of files(src))
  for (const m of readFileSync(f, "utf8").matchAll(/\bt\(\s*["']([\w.]+)["']/g))
    used.add(m[1]);

const unused = [...defined].filter((k) => !used.has(k));
const unknown = [...used].filter((k) => !defined.has(k));
for (const k of unused) console.error(`unused text key: ${k}`);
for (const k of unknown) console.error(`unknown text key: ${k}`);
if (unused.length || unknown.length) process.exit(1);
console.log(`text keys ok: ${defined.size}`);
