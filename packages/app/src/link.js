// "Open a channel with this provider", from outside the app:
//
//   <console>/?open=<provider base URL>          a plain link (open/index.html forwards here)
//   <console>/?open=web+subbit:<provider URL>    the same, via the manifest's protocol_handlers
//
// An unknown provider is added (after asking) under its host name, then New channel
// opens with it chosen. A known one has its terms refetched. Nothing is queued: the
// dialog is the user's to fill in.
import { J, fetchProvider, nav, note, run, store } from "./engine.js";
import { ask } from "./confirm.js";

const trim = (u) => u.replace(/\/+$/, "");

export async function openLink(link) {
  let url;
  try {
    url = new URL(link.replace(/^web\+subbit:/i, ""));
  } catch {
    return note(`not a provider link: ${link}`, true);
  }
  if (url.protocol !== "https:" && url.protocol !== "http:")
    return note(`not a provider link: ${link}`, true);
  const base = trim(url.href);
  const rows = J(store.value.providersRowsJson());
  let label = rows.find((p) => trim(p.base_url) === base)?.label;
  if (!label) {
    const yes = await ask({
      title: "Add this provider?",
      what: base,
      warn: "A link asked to open a channel with it. Its terms are fetched now; nothing is paid until you open a channel.",
      label: "Add",
      icon: "plus",
      danger: false,
    });
    if (!yes) return;
    label = url.hostname;
    for (let i = 2; rows.some((p) => p.label === label); i++)
      label = `${url.hostname}-${i}`;
  }
  if (!(await run(() => fetchProvider(label, base)))) return;
  nav.tab = "channels";
  nav.dialog = { kind: "open", provider: label };
}
