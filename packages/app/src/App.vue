<script setup>
import { t } from "./text.js";
import { computed } from "vue";
import {
  nav,
  host,
  prefs,
  update,
  view,
  goSettings,
  J,
  stamp,
} from "./engine.js";
import Channels from "./views/Channels.vue";
import Tx from "./views/Tx.vue";
import TxPage from "./views/TxPage.vue";
import Log from "./views/Log.vue";
import Floe from "./settings/Floe.vue";
import { health } from "./health.js";
import Mode from "./settings/Mode.vue";
import Display from "./settings/Display.vue";
import Wallet from "./settings/Wallet.vue";
import Providers from "./settings/Providers.vue";
import Assets from "./settings/Assets.vue";
import Keys from "./settings/Keys.vue";
import Validators from "./settings/Validators.vue";
import Data from "./settings/Data.vue";
import Icon from "./components/Icon.vue";
import StorageProblem from "./views/StorageProblem.vue";
import Toasts from "./components/Toasts.vue";
import Confirm from "./components/Confirm.vue";
import SetupWizard from "./views/SetupWizard.vue";
import NewChannel from "./views/NewChannel.vue";
import TopUp from "./views/TopUp.vue";
import ChannelPage from "./views/ChannelPage.vue";

const tabs = computed(() => [
  "channels",
  "tx",
  ...(prefs.showLogs ? ["log"] : []),
  "settings",
]);
const icons = {
  settings: "settings",
  channels: "list",
  tx: "send",
  log: "log",
  connections: "globe",
  mode: "sliders",
  wallet: "wallet",
  providers: "server",
  assets: "coin",
  keys: "key",
  validators: "shield",
  display: "eye",
  data: "database",
};
const sections = {
  connections: Floe,
  mode: Mode,
  display: Display,
  wallet: Wallet,
  providers: Providers,
  assets: Assets,
  keys: Keys,
  validators: Validators,
  data: Data,
};
const useViews = {
  channels: Channels,
  channel: ChannelPage,
  tx: Tx,
  log: Log,
};

const cfg = view((s) => J(s.configJson()));
const queued = view((s) => s.txCount());
const hostName = computed(() => {
  try {
    return new URL(cfg.value.floe_url).host;
  } catch {
    return cfg.value.floe_url;
  }
});
const STATE = {
  none: "not configured",
  off: "off",
  checking: "checking…",
  ok: "ok",
  ko: "failing",
};
const since = (at) => (at ? ` (${stamp(at)})` : "");
const conns = computed(() => {
  const c = cfg.value;
  const line = (name, what) => {
    const h = health[name];
    return `${what}: ${STATE[h.state]}${since(h.at)}${h.msg ? " — " + h.msg : ""}`;
  };
  return [
    {
      name: "floe",
      icon: "globe",
      go: "connections",
      title: line("floe", `Floe ${hostName.value || ""} (${c.network})`),
    },
    {
      name: "index",
      icon: "database",
      go: "connections",
      title: line("index", "Index"),
    },
    {
      name: "providers",
      icon: "server",
      go: "providers",
      title: line("providers", "Providers"),
    },
    {
      name: "wallet",
      icon: "wallet",
      go: "wallet",
      title: line(
        "wallet",
        `Wallet${host.session ? " " + (host.session.name ?? host.session.backend) : ""}`,
      ),
    },
  ].filter((x) => x.name !== "index" || c.index_url); // optional: unset, Floe stands in
});
const current = computed(() =>
  nav.tab === "settings"
    ? sections[nav.section]
    : nav.tab === "tx" && nav.tx
      ? TxPage
      : useViews[nav.tab],
);
const cap = (n) => n[0].toUpperCase() + n.slice(1);
</script>

<template>
  <!-- The browser cannot keep data, or the stored data is unreadable: say so first. -->
  <div v-if="host.problem" class="page" data-mode="problem">
    <hr />
    <header>
      <span class="brand"
        ><img src="/favicon.png" alt="" /> Subbit console</span
      >
    </header>
    <hr />
    <main><StorageProblem /></main>
  </div>

  <!-- First run, no store: the setup wizard is the whole app. -->
  <div v-else-if="host.firstRun" class="page" data-mode="setup">
    <hr />
    <header>
      <span class="brand"
        ><img src="/favicon.png" alt="" /> Subbit console</span
      >
    </header>
    <hr />
    <main><SetupWizard /></main>
  </div>

  <div
    v-else
    class="page"
    :data-mode="nav.tab === 'settings' ? 'settings' : 'use'"
  >
    <p v-if="update.ready" class="banner update" role="status">
      {{ t("app.update") }}
      <button class="small primary" @click="update.apply()">
        Reload to update
      </button>
    </p>
    <p v-if="host.sessionOnly" class="banner warn" role="status">
      {{ t("app.sessionOnly") }}
    </p>
    <p
      v-else-if="host.persistWarning && host.persist !== 'granted'"
      class="banner warn"
      role="status"
    >
      {{
        host.persist === "unsupported"
          ? t("app.persistUnsupported")
          : t("app.persistDenied")
      }}
      {{ t("app.persistRisk") }}
      <button class="small" @click="goSettings('data')">Back up now</button>
      <button class="small" @click="host.persistWarning = false">
        Dismiss
      </button>
    </p>
    <hr />
    <header>
      <a class="brand" href="./"
        ><img src="/favicon.png" alt="" /> Subbit console</a
      >
      <!-- One icon per connection, coloured by how it is doing (health.js). -->
      <span id="conn" aria-label="Connections">
        <button
          v-for="c in conns"
          :key="c.name"
          type="button"
          class="conn"
          :class="health[c.name].state"
          :title="c.title"
          :aria-label="c.title"
          @click="goSettings(c.go)"
        >
          <Icon :name="c.icon" />
        </button>
      </span>
    </header>
    <hr />
    <nav id="tabs" aria-label="Main">
      <button
        v-for="n in tabs"
        :key="n"
        :class="{
          on: nav.tab === n || (n === 'channels' && nav.tab === 'channel'),
        }"
        :aria-current="nav.tab === n ? 'page' : undefined"
        :aria-label="cap(n)"
        :title="cap(n)"
        @click="((nav.tab = n), (nav.tx = null))"
      >
        <Icon :name="icons[n]" /><span class="lbl">{{ cap(n) }}</span
        ><span v-if="n === 'tx' && queued" class="count"> ({{ queued }})</span>
      </button>
    </nav>
    <nav
      v-if="nav.tab === 'settings'"
      id="sections"
      aria-label="Settings sections"
    >
      <button
        v-for="n in Object.keys(sections)"
        :key="n"
        :class="{ on: nav.section === n }"
        :aria-current="nav.section === n ? 'page' : undefined"
        @click="nav.section = n"
      >
        <Icon :name="icons[n]" /><span class="lbl">{{ cap(n) }}</span>
      </button>
    </nav>
    <main class="tab on"><component :is="current" /></main>
    <NewChannel v-if="nav.dialog?.kind === 'open'" />
    <TopUp v-if="nav.dialog?.kind === 'topup'" />
  </div>

  <!-- Every transient message, on every screen. -->
  <Toasts />
  <Confirm />
</template>
