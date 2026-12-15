import init, { JsStamp } from "./pkg/subbit_stamp.js";
import initDdd, * as ddd from "./pkg/ddd.js";
import { paidChat } from "./paid-chat.mjs";

await Promise.all([init(), initDdd()]);
const form = document.querySelector("form");
const input = form.querySelector("input");
const write = document.querySelector("#write");
const status = document.querySelector("#status");
let chat;

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  write.disabled = true;
  chat = undefined;
  try {
    const stamp = JsStamp.fromSetup(input.value.trim(), 300n);
    chat = await paidChat(location.origin, stamp, ddd);
    status.textContent = `One chat message (blob + ref): ${chat.quote} lovelace.`;
    write.disabled = false;
  } catch (error) {
    status.textContent = error.message;
  } finally {
    input.value = "";
  }
});

write.addEventListener("click", async () => {
  const current = chat;
  write.disabled = true;
  try {
    await current.send();
    status.textContent =
      "Paid for two writes; the recipient read the message for free.";
  } catch (error) {
    status.textContent = error.message;
  } finally {
    if (chat === current) write.disabled = false;
  }
});
