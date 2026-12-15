// The portal: the widget's display surface, one DOM implementation of the
// shell's `createPortal` seam. Every style and node lives inside a closed
// shadow root, so the app's DOM and CSS are untouched. With no host element
// the badge floats (bottom right); an app that renders an empty host — say
// <ddd-transport> in Settings — gets the panel mounted inside it instead.

const ada = (n) =>
  n % 1_000_000n === 0n ? `${n / 1_000_000n} ₳` : `${n} lovelace`;

const line = (o) =>
  o.kind === "paid"
    ? `paid ${ada(o.cost)} for ${o.path}${o.rounds > 1 ? " (resynced, then paid)" : ""}; committed ${ada(o.committed)}`
    : o.kind === "declined"
      ? `declined ${ada(o.cost)} for ${o.path}`
      : `refused: ${o.cause} (HTTP ${o.status})`;

export function createPortal({ mount, onSetup }) {
  const host = mount ?? document.createElement("div");
  if (!mount) {
    host.style.cssText =
      "position:fixed;right:12px;bottom:12px;z-index:2147483647";
    document.body.append(host);
  }
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `
    <style>
      :host { all: initial; }
      #badge {
        font: 13px/1.2 system-ui, sans-serif; padding: 6px 10px;
        border-radius: 999px; border: 1px solid #888; background: #fff;
        cursor: pointer;
      }
      #panel {
        position: absolute; right: 0; bottom: 32px; width: 280px;
        font: 13px/1.4 system-ui, sans-serif; color: #222;
        background: #fff; border: 1px solid #ccc; border-radius: 8px;
        padding: 10px; box-shadow: 0 4px 16px rgba(0, 0, 0, .2);
      }
      .row { margin: 6px 0; }
      #setup { width: 168px; }
      #error { color: #b00020; margin: 6px 0 0; }
    </style>
    <button id="badge">subbit: connect</button>
    <div id="panel" hidden>
      <form class="row" id="connect">
        <input id="setup" type="password" autocomplete="off"
          placeholder="stamp setup" required />
        <button>Connect</button>
      </form>
      <div class="row" id="status" hidden></div>
      <div class="row" id="consent" hidden>
        <div id="ask"></div>
        <button id="allow">Allow</button>
        <button id="decline">Decline</button>
      </div>
      <p id="error" hidden></p>
    </div>`;
  const $ = (id) => root.querySelector(`#${id}`);
  const badge = $("badge");
  const panel = $("panel");
  const form = $("connect");
  const input = $("setup");
  const status = $("status");
  const consentBox = $("consent");
  const ask = $("ask");
  const error = $("error");
  let answer = null;

  badge.onclick = () => (panel.hidden = !panel.hidden);

  form.onsubmit = async (event) => {
    event.preventDefault();
    const text = input.value.trim();
    if (!text) return;
    input.value = "";
    error.hidden = true;
    const button = form.querySelector("button");
    button.disabled = true;
    try {
      await onSetup(text);
    } catch (e) {
      error.textContent = e?.message ?? String(e);
      error.hidden = false;
    } finally {
      button.disabled = false;
    }
  };

  // The portal is also the default consent: a quote the human may decline,
  // which rejects the call before any payment round. Writes serialize in the
  // core, so one question is on screen at a time.
  const consent = (quote) => {
    if (answer) return Promise.resolve(false);
    ask.textContent = `Pay ${ada(quote.cost)} for ${quote.path}?`;
    consentBox.hidden = false;
    return new Promise((resolve) => {
      answer = (value) => {
        answer = null;
        consentBox.hidden = true;
        resolve(value);
      };
    });
  };
  $("allow").onclick = () => answer?.(true);
  $("decline").onclick = () => answer?.(false);

  const render = (vm) => {
    badge.textContent =
      vm.phase === "ready" ? `subbit ${ada(vm.balance)}` : "subbit: connect";
    form.hidden = vm.phase === "ready";
    status.hidden = vm.phase !== "ready";
    if (vm.phase === "ready") {
      status.replaceChildren(
        ...[`committed ${ada(vm.balance)}`, vm.last ? line(vm.last) : null]
          .filter(Boolean)
          .map((text) => {
            const div = document.createElement("div");
            div.textContent = text;
            return div;
          }),
      );
    }
  };

  return { render, consent };
}
