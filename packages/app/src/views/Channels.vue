<script setup>
import { t } from "../text.js";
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
  stamp,
  pollStatus,
} from "../engine.js";
import { toast } from "../toast.js";
import GettingStarted from "./GettingStarted.vue";
import Mono from "../components/Mono.vue";
import TagToggle from "../components/TagToggle.vue";

// The route is the view: scope, search, order and how many are shown only
// change the query of #/channels, and the list renders from it. Each change
// is a new history entry, so Back undoes it, and leaving the list and coming
// back restores it.
const L = computed(() => nav.list ?? {});
// Any change but paging starts again from the first page.
const setList = (patch, keepPage = false) => {
  const next = { ...L.value, ...patch };
  if (!keepPage) delete next.n;
  nav.list = Object.fromEntries(
    Object.entries(next).filter(([, v]) => v !== "" && v != null),
  );
};
const SCOPES = [
  ["mine", "mine"],
  ["known", "known"],
  ["all", "all on chain"],
];
const scope = computed(() => L.value.scope ?? "mine");
const setScope = (v) => setList({ scope: v === "mine" ? "" : v });
const search = computed(() => L.value.q ?? "");
// The box is local so typing is not a history entry per key; the route follows
// shortly after, and the box follows the route (Back, a link, Clear search).
const typed = ref(search.value);
watch(search, (v) => (typed.value = v));
let debounce;
const onSearch = () => {
  clearTimeout(debounce);
  debounce = setTimeout(() => setList({ q: typed.value.trim() }), 250);
};
const clearSearch = () => setList({ q: "" });
// Header click: ascending, reversed, then back to the default order.
const sort = computed(() => L.value.sort ?? "");
const reverse = computed(() => L.value.rev === "1");
const sortBy = (col) => {
  if (sort.value !== col) setList({ sort: col, rev: "" });
  else if (!reverse.value) setList({ rev: "1" });
  else setList({ sort: "", rev: "" });
};
// Phones have no table header: the same sort as a select and a direction toggle.
const COLUMNS = [
  ["consumer", "consumer"],
  ["provider", "provider"],
  ["tag", "tag"],
  ["state", "state"],
  ["recent", "recent"],
];
const pickSort = (col) => setList({ sort: col, rev: "" });
const flipSort = () => setList({ rev: reverse.value ? "" : "1" });
const ariaSort = (col) =>
  sort.value !== col ? "none" : reverse.value ? "descending" : "ascending";
const arrow = (col) =>
  sort.value === col ? (reverse.value ? " ▲" : " ▼") : "";
const expandDone = computed(() => L.value.done === "1");
const toggleDone = () => setList({ done: expandDone.value ? "" : "1" }, true);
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

// The engine scopes, searches, groups, orders and cuts (`LineageView::list`):
// only the rows shown cross into JS. Re-read on the engine tick, which a
// running sync bumps at most a few times a second.
const query = computed(() =>
  JSON.stringify({
    scope: scope.value,
    search: search.value,
    sort: sort.value || null,
    reverse: reverse.value,
    expand_done: expandDone.value,
    limit: limit.value,
  }),
);
const empty = {
  groups: [],
  hidden: { by_search: 0, in_known: 0, in_all: 0 },
  mine_unsignable: false,
};
const list = view((s) =>
  host.fetched
    ? J(
        s.channelListJson(
          depth.value,
          query.value,
          -new Date().getTimezoneOffset(),
        ),
      )
    : empty,
);
const groups = computed(() => list.value.groups.filter((g) => g.count > 0));
const rows = computed(() => groups.value.flatMap((g) => g.rows));
// What the list can reach: every group's count, done only when expanded.
const total = computed(() =>
  groups.value.reduce(
    (n, g) => n + (g.kind !== "done" || expandDone.value ? g.count : 0),
    0,
  ),
);
const hidden = computed(() => list.value.hidden);
const groupName = (g) => g.kind.replace("_", " ");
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
  nav.pick = rows.value.some((o) => o.keytag === r.keytag && o.id !== r.id)
    ? r.id
    : null;
  nav.channel = r.keytag;
  nav.tab = "channel";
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
      <Info :text="t('channels.help')" />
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
          >last updated {{ stamp(host.lastRefresh.ms) }} ({{
            host.lastRefresh.txos
          }}
          txos)</template
        >
        <template v-else-if="host.fetched"
          >last updated in an earlier session</template
        >
        <template v-else>not fetched yet</template>
        <template v-if="pollStatus.text"> · {{ pollStatus.text }}</template>
      </span>
    </div>

    <template v-if="host.fetched">
      <div class="chips">
        <span class="chips" role="group" aria-label="Scope">
          <button
            v-for="[k, l] in SCOPES"
            :key="k"
            :class="{ on: scope === k }"
            :aria-pressed="scope === k"
            @click="setScope(k)"
          >
            {{ l }}
          </button>
        </span>
        <input
          type="search"
          v-model="typed"
          placeholder="search tag, provider, keytag"
          aria-label="Search channels"
          @input="onSearch"
        />
        <span class="phone-sort">
          <select
            :value="sort"
            aria-label="Sort channels"
            @change="pickSort($event.target.value)"
          >
            <option value="">sort: needs action, then recent</option>
            <option v-for="[k, l] in COLUMNS" :key="k" :value="k">
              sort: {{ l }}
            </option>
          </select>
          <button
            v-if="sort"
            :aria-pressed="reverse"
            :aria-label="reverse ? 'Sorted descending' : 'Sorted ascending'"
            @click="flipSort"
          >
            {{ reverse ? "▲" : "▼" }}
          </button>
        </span>
      </div>
      <div v-if="!groups.length" class="dim" data-empty>
        <p>
          {{ t("channels.empty") }}
          <template v-if="hidden.by_search">
            {{ t("channels.hiddenBySearch", { n: hidden.by_search }) }}
            <button class="small link" @click="clearSearch">Clear search</button
            >{{ " " }}</template
          >
          <template v-if="hidden.in_known">
            · {{ t("channels.hiddenInKnown", { n: hidden.in_known }) }}
            <button class="small link" @click="setScope('known')">
              Show known</button
            >{{ " " }}</template
          >
          <template v-if="hidden.in_all">
            · {{ t("channels.hiddenInAll", { n: hidden.in_all }) }}
            <button class="small link" @click="setScope('all')">
              Show all
            </button>
          </template>
        </p>
      </div>
      <table v-else>
        <thead>
          <tr>
            <th :aria-sort="ariaSort('consumer')">
              <button class="link" @click="sortBy('consumer')">
                Consumer{{ arrow("consumer") }}
              </button>
            </th>
            <th :aria-sort="ariaSort('provider')">
              <button class="link" @click="sortBy('provider')">
                Provider{{ arrow("provider") }}
              </button>
            </th>
            <th :aria-sort="ariaSort('tag')">
              <button class="link" @click="sortBy('tag')">
                Tag{{ arrow("tag") }}
              </button>
            </th>
            <th :aria-sort="ariaSort('state')">
              <button class="link" @click="sortBy('state')">
                State{{ arrow("state") }}
              </button>
            </th>
            <th class="num">Funds</th>
            <th class="num">Subbed</th>
            <th :aria-sort="ariaSort('recent')">
              <button class="link" @click="sortBy('recent')">
                Recent{{ arrow("recent") }}
              </button>
            </th>
          </tr>
        </thead>
        <template v-for="g in groups" :key="g.kind">
          <tbody class="grp" :data-group="g.kind">
            <tr>
              <th colspan="7">
                <button
                  v-if="g.kind === 'done'"
                  class="link"
                  :aria-expanded="expandDone"
                  @click="toggleDone"
                >
                  {{ expandDone ? "▾" : "▸" }} {{ groupName(g) }} ({{
                    g.count
                  }})
                </button>
                <template v-else>{{ groupName(g) }} ({{ g.count }})</template>
              </th>
            </tr>
          </tbody>
          <!-- One tbody per channel. -->
          <tbody v-for="r in g.rows" :key="r.id" :data-lines="r.lines.length">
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
                  <span :class="r.tone" :title="r.state">{{
                    r.cells.stage
                  }}</span
                  ><span v-if="r.pending" class="good" :title="r.finality"
                    >*</span
                  ><span v-if="r.cells.elapse" class="dim small">
                    ↩ {{ r.cells.elapse }}</span
                  >
                  <strong v-if="r.need" class="need"
                    >{{ r.need.action
                    }}<template v-if="r.need.by">
                      before {{ r.need.by }}</template
                    ></strong
                  >
                  <span v-if="r.in_flight" class="dim small">
                    <template v-if="r.in_flight.queued">queued</template
                    ><template v-if="r.in_flight.queued && r.in_flight.tx">
                      · </template
                    ><a
                      v-if="r.in_flight.tx"
                      :href="`#/tx/${r.in_flight.tx}`"
                      data-tx
                      >tx</a
                    ></span
                  >
                  <span v-if="r.elapse_from" class="dim small">
                    elapse from {{ r.elapse_from }}</span
                  >
                </span>
              </td>
              <td v-if="r.cells.funds" data-label="Funds" class="num">
                <span class="v"
                  >{{ r.cells.funds
                  }}<span v-if="r.cells.unit" class="dim unit">
                    {{ r.cells.unit }}</span
                  ></span
                >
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
                  class="small"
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
        </template>
      </table>
      <p v-if="groups.length && (total > rows.length || L.n)" class="dim">
        {{ rows.length }} of {{ total }}
        <template v-if="total > rows.length">
          · <button class="small link" @click="more">more</button> ·
          <button class="small link" @click="showAll">all</button>
        </template>
        <template v-if="L.n">
          · <button class="small link" @click="fewer">fewer</button>
        </template>
      </p>
      <p v-if="list.mine_unsignable" class="dim">
        {{ t("channels.unsignable") }}
      </p>
    </template>
    <p v-else class="dim">
      {{ t("channels.notFetched", { url: cfg.floe_url }) }}
    </p>
  </section>
</template>
