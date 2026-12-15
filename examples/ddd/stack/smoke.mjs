import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { paidChat } from "./web/paid-chat.mjs";

const server = process.argv[2];
const pkg = process.env.STACK_STAMP_PKG;
const wasm = process.env.STACK_DDD_WASM;
const ddd = await import(pathToFileURL(resolve(wasm, "ddd.js")).href);
ddd.initSync({ module: readFileSync(resolve(wasm, "ddd_bg.wasm")) });
const { default: init, JsStamp } = await import(
  pathToFileURL(resolve(pkg, "subbit_stamp.js")).href
);
await init({
  module_or_path: readFileSync(resolve(pkg, "subbit_stamp_bg.wasm")),
});
const stamp = JsStamp.fromSetup(readFileSync(0, "utf8").trim(), 300n);
const chat = await paidChat(server, stamp, ddd);
if (chat.quote !== 2_000_000n)
  throw new Error(`Expected a 2 ADA quote, got ${chat.quote} lovelace`);
await chat.send();
console.log(
  `ddd-smoke: paid ${chat.quote} lovelace for two PUTs; free read-back matched`,
);
