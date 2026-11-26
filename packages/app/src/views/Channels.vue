<script setup>
import { computed, ref, watch } from "vue";
import {
  host,
  nav,
  store,
  view,
  run,
  note,
  J,
  refreshChannels,
  goSettings,
  sync,
} from "../engine.js";
import { toast } from "../toast.js";
import GettingStarted from "./GettingStarted.vue";
import Mono from "../components/Mono.vue";
import TagToggle from "../components/TagToggle.vue";

// The route is the view: every control (filters, order, how many shown) only
// changes the query of #/channels, and the table renders from it. Each change
// is a new history entry, so Back undoes it, and leaving the list and coming
// back restores it.
const L = computed(() => nav.list ?? {});
// Filter and order changes start again from the first page.
const setList = (patch, keepPage = false) => {
  const next = { ...L.value, ...patch };
  if (!keepPage) delete next.n;
  nav.list = Object.fromEntries(
    Object.entries(next).filter(([, v]) => v !== "" && v != null),
  );
};
const flag = (key) =>
  computed({
    get: () => L.value[key] === "1",
    set: (on) => setList({ [key]: on ? "1" : "" }),
  });
const text = (key) =>
  computed({
    get: () => L.value[key] ?? "",
    set: (v) => setList({ [key]: v }),
  });
const showUnknown = flag("unknown");
const stateFilter = text("state");
const mineOnly = flag("mine");
const finality = text("finality"); // "", "pending" or "final"
// Row order (the engine's `RowSort`); clicking the same column again reverses it.
const sort = computed({
  get: () => L.value.sort ?? "activity",
  set: (v) => setList({ sort: v === "activity" ? "" : v, rev: "" }),
});
const reverse = flag("rev");
const SORTS = [
  ["activity", "activity"],
  ["recent", "most recent"],
  ["state", "state"],
  ["finality", "pending first"],
  ["consumer", "consumer"],
  ["provider", "provider"],
  ["tag", "tag"],
];
const sortBy = (key) =>
  sort.value === key ? (reverse.value = !reverse.value) : (sort.value = key);
const arrow = (key) =>
  sort.value === key ? (reverse.value ? " ▲" : " ▼") : "";
// A long list is shown a page at a time; a channel's earlier lines are in its details.
// Page size and confirmation depth are display settings (Settings → Display).
const cfg = view((s) => J(s.configJson()));
const PAGE = computed(() => cfg.value.display.page_size || 0);
const depth = computed(() => cfg.value.display.confirmation_depth || 10);
// How many rows: `n` in the route ("all", or a count), else one page.
const limit = computed(() =>
  L.value.n === "all" ? 0 : Number(L.value.n) || PAGE.value,
);
const more = () => setList({ n: String(limit.value + PAGE.value) }, true);
const showAll = () => setList({ n: "all" }, true);
const fewer = () => setList({ n: "" }, true);

// The engine filters, counts and cuts the rows (`LineageView::page`): only the
// page shown crosses into JS, however many channels there are. Re-read on the
// engine tick, which a running sync bumps at most a few times a second.
const query = computed(() =>
  JSON.stringify({
    show_unknown: showUnknown.value,
    state: stateFilter.value,
    mine_only: mineOnly.value,
    finality: finality.value,
    sort: sort.value,
    reverse: reverse.value,
    limit: limit.value,
  }),
);
const empty = {
  shown: 0,
  hidden: 0,
  tally: [],
  pending: 0,
  matching: 0,
  rows: [],
  mine_unsignable: false,
};
const page = view((s) =>
  host.fetched ? J(s.channelRowsPageJson(depth.value, query.value)) : empty,
);
const shown = computed(() => page.value.rows);
const progressText = computed(() => {
  const p = sync.progress;
  if (!p) return "starting";
  switch (p.phase) {
    case "index":
      return `index page ${p.pages}, ${p.channels} channels`;
    case "history":
      return "fetching history from Floe";
    case "spends":
      return p.total
        ? `${p.channels} channels, resolving spends ${p.done}/${p.total}`
        : `${p.channels} channels`;
    case "live":
      return `${p.channels} channels, fetching live txos`;
    default:
      return p.phase;
  }
});
// A channel's own page; the row id only when another row shares its keytag.
const details = (r) => {
  nav.pick = shown.value.some((o) => o.keytag === r.keytag && o.id !== r.id)
    ? r.id
    : null;
  nav.channel = r.keytag;
  nav.tab = "channel";
};
// The last sync's time: just the time today, else the date too.
const when = (ms) => {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString()
    : d.toLocaleString();
};
const hasProvider = view((s) => J(s.providersJson()).some(([, e]) => e.terms));
// Without a provider with terms there is nothing to open against: the button
// stays visible but says why, rather than opening an empty dialog.
const newChannel = () =>
  hasProvider.value
    ? (nav.dialog = { kind: "open" })
    : toast(
        "Provider required: add one with terms in Settings → Providers",
        "error",
      );

const queueStep = (r, action) =>
  action === "Add"
    ? (nav.dialog = { kind: "topup", row: r })
    : run(() => {
        const replaced = store.value.queueWant(
          r.keytag,
          JSON.stringify(action),
        );
        note(
          replaced
            ? `queued ${action} (replaced ${replaced})`
            : `queued ${action}`,
        );
      });
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <GettingStarted />
  <section>
    <h2>
      Channels
      <Info
        text="Every channel the index (or Floe) knows at the validator. ★ mine: its consumer or IOU key is one you have added (Settings → Keys), so you are on its consumer side. Steps also need a key you can sign with. Unknown: neither side is a key, consumer or provider you know; hidden unless ticked. Refresh to update; steps you pick are queued."
      />
    </h2>
    <div class="row">
      <button class="primary" @click="refreshChannels">
        <Icon name="refresh" /><span class="lbl">Refresh</span>
      </button>
      <button
        :class="{ off: !hasProvider }"
        :aria-disabled="!hasProvider"
        @click="newChannel"
      >
        <Icon name="plus" /><span class="lbl">New channel</span>
      </button>
      <span class="dim grow">
        <template v-if="sync.syncing">syncing… {{ progressText }}</template>
        <template v-else-if="sync.error"
          ><span class="bad">sync failed: {{ sync.error }}</span></template
        >
        <template v-else-if="host.lastRefresh"
          >last updated {{ when(host.lastRefresh.ms) }} ({{
            host.lastRefresh.txos
          }}
          txos)</template
        >
        <template v-else-if="host.fetched"
          >last updated in an earlier session</template
        >
        <template v-else>not fetched yet</template>
      </span>
    </div>

    <template v-if="host.fetched">
      <div class="chips">
        <button :class="{ on: !stateFilter }" @click="stateFilter = ''">
          all {{ page.shown }}
        </button>
        <button
          v-for="[s, n] in page.tally"
          :key="s"
          :class="{ on: stateFilter === s }"
          @click="stateFilter = s"
        >
          {{ s }} {{ n }}
        </button>
        <button
          :class="{ on: finality === 'pending' }"
          title="Not yet final"
          @click="finality = finality === 'pending' ? '' : 'pending'"
        >
          pending {{ page.pending }}
        </button>
        <button
          :class="{ on: finality === 'final' }"
          @click="finality = finality === 'final' ? '' : 'final'"
        >
          final {{ page.shown - page.pending }}
        </button>
        <label class="check"
          ><input type="checkbox" v-model="mineOnly" /> mine</label
        >
        <label class="check"
          >sort
          <select v-model="sort" aria-label="Sort channels by">
            <option v-for="[k, l] in SORTS" :key="k" :value="k">{{ l }}</option>
          </select>
          <button
            class="small"
            :aria-pressed="reverse"
            :title="reverse ? 'Reversed' : 'Reverse the order'"
            @click="reverse = !reverse"
          >
            {{ reverse ? "▲" : "▼" }}
          </button></label
        >
        <label class="check">
          <input type="checkbox" v-model="showUnknown" /> unknown<template
            v-if="page.hidden"
          >
            ({{ page.hidden }} hidden)</template
          >
        </label>
        <Info
          text="Channels where neither side is a key or consumer you know are hidden unless you tick unknown."
        />
      </div>
      <p v-if="!page.matching" class="dim">
        {{
          page.hidden && !showUnknown
            ? `No channels with a known participant (${page.hidden} unknown hidden).`
            : "No channels found."
        }}
      </p>
      <table v-else>
        <thead>
          <tr>
            <th>
              <button class="link" @click="sortBy('consumer')">
                Consumer{{ arrow("consumer") }}
              </button>
            </th>
            <th>
              <button class="link" @click="sortBy('provider')">
                Provider{{ arrow("provider") }}
              </button>
            </th>
            <th>
              <button class="link" @click="sortBy('tag')">
                Tag{{ arrow("tag") }}
              </button>
            </th>
            <th>
              <button class="link" @click="sortBy('state')">
                State{{ arrow("state") }}
              </button>
            </th>
            <th class="num">Funds</th>
            <th class="num">Subbed</th>
            <th></th>
          </tr>
        </thead>
        <!-- One tbody per channel. -->
        <tbody v-for="r in shown" :key="r.id" :data-lines="r.lines.length">
          <tr>
            <td data-label="Consumer">
              <span class="v"
                ><template v-if="r.mine">★ </template
                ><Mono :v="r.consumer" :copy="r.consumer_key"
              /></span>
            </td>
            <td data-label="Provider">
              <span class="v"
                ><Mono :v="r.provider" :copy="r.provider_key"
              /></span>
            </td>
            <td data-label="Tag">
              <span class="v tagcell">
                <TagToggle :r="r" /><Mono :v="r.tag_text" :copy="r.tag" />
              </span>
            </td>
            <td data-label="State">
              <span class="v">
                <span :class="r.tone" :title="r.state">{{ r.cells.stage }}</span
                ><span v-if="r.pending" class="good" :title="r.finality">*</span
                ><span v-if="r.cells.elapse" class="dim small">
                  ↩ {{ r.cells.elapse }}</span
                >
              </span>
            </td>
            <td v-if="r.cells.funds" data-label="Funds" class="num">
              <span class="v">{{ r.cells.funds }}</span>
            </td>
            <td v-else class="num empty"></td>
            <td v-if="r.cells.subbed" data-label="Subbed" class="num">
              <span class="v"
                >{{ r.cells.subbed
                }}<span v-if="r.cells.unit" class="dim unit">
                  {{ r.cells.unit }}</span
                ></span
              >
            </td>
            <td v-else class="num empty"></td>
            <td class="act">
              <button
                class="small ico"
                title="Details: every line and txo"
                aria-label="Details"
                data-details
                @click="details(r)"
              >
                <Icon name="expand" />
              </button>
              <button
                v-for="a in r.actions"
                :key="a"
                class="small"
                :disabled="!r.can_sign"
                @click="queueStep(r, a)"
              >
                {{ a }}
              </button>
            </td>
          </tr>
        </tbody>
      </table>
      <p v-if="page.matching > shown.length || L.n" class="dim">
        {{ shown.length }} of {{ page.matching }}
        <template v-if="page.matching > shown.length">
          · <button class="small link" @click="more">more</button> ·
          <button class="small link" @click="showAll">all</button>
        </template>
        <template v-if="L.n">
          · <button class="small link" @click="fewer">fewer</button>
        </template>
      </p>
      <p v-if="page.mine_unsignable" class="dim">
        ★ = yours. Steps need a key you hold (Settings → Keys, or the embedded
        wallet).
      </p>
    </template>
    <p v-else class="dim">
      Not fetched yet. Refresh to load from Floe ({{ cfg.floe_url }}).
    </p>
  </section>
</template>
