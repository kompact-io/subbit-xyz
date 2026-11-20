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
} from "../engine.js";
import { toast } from "../toast.js";
import GettingStarted from "./GettingStarted.vue";
import Mono from "../components/Mono.vue";

const depth = ref("");
const showUnknown = ref(false);
const stateFilter = ref("");
const mineOnly = ref(false);
// A long list is shown a page at a time; earlier lines of a channel fold away.
const PAGE = 50;
const limit = ref(PAGE);
const open = ref({}); // channel id -> its earlier lines are shown

const all = view((s) =>
  host.fetched ? J(s.channelRowsJson(Number(depth.value) || 10)) : [],
);
const known = computed(() =>
  showUnknown.value ? all.value : all.value.filter((r) => r.known),
);
const hidden = computed(() => all.value.length - known.value.length);
const stateOf = (r) => r.state.split(" -- ")[0]; // "Opened -- 5 ada funded" -> "Opened"
const tally = computed(() => {
  const t = {};
  for (const r of known.value) t[stateOf(r)] = (t[stateOf(r)] ?? 0) + 1;
  return t;
});
const rows = computed(() =>
  known.value.filter(
    (r) =>
      (!stateFilter.value || stateOf(r) === stateFilter.value) &&
      (!mineOnly.value || r.mine),
  ),
);
const shown = computed(() => rows.value.slice(0, limit.value));
watch([stateFilter, mineOnly, showUnknown, depth], () => (limit.value = PAGE));
const toggle = (r) =>
  (open.value = { ...open.value, [r.id]: !open.value[r.id] });
const cfg = view((s) => J(s.configJson()));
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
        text="Channels read from Floe. Refresh to update. Steps you pick are queued."
      />
    </h2>
    <div class="row">
      <button class="primary" @click="run(refreshChannels)">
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
        <template v-if="host.lastRefresh"
          >updated {{ host.lastRefresh.at }} ({{
            host.lastRefresh.txos
          }}
          txos)</template
        >
        <template v-else>not fetched yet</template>
      </span>
    </div>

    <template v-if="host.fetched">
      <div class="chips">
        <button :class="{ on: !stateFilter }" @click="stateFilter = ''">
          all {{ known.length }}
        </button>
        <button
          v-for="(n, s) in tally"
          :key="s"
          :class="{ on: stateFilter === s }"
          @click="stateFilter = s"
        >
          {{ s }} {{ n }}
        </button>
        <label class="check"
          ><input type="checkbox" v-model="mineOnly" /> mine</label
        >
        <label class="check">
          <input type="checkbox" v-model="showUnknown" /> unknown<template
            v-if="hidden"
          >
            ({{ hidden }} hidden)</template
          >
        </label>
        <Info
          text="Channels where neither side is a key or consumer you know are hidden unless you tick unknown."
        />
      </div>
      <p v-if="!rows.length" class="dim">
        {{
          hidden && !showUnknown
            ? `No channels with a known participant (${hidden} unknown hidden).`
            : "No channels found."
        }}
      </p>
      <table v-else>
        <thead>
          <tr>
            <th>Consumer</th>
            <th>Provider</th>
            <th>Tag</th>
            <th>State</th>
            <th></th>
          </tr>
        </thead>
        <!-- One tbody per channel: its row, then (when opened) its earlier lines. -->
        <tbody v-for="r in shown" :key="r.id">
          <tr>
            <td data-label="Consumer">
              <span class="v"
                ><template v-if="r.mine">★ </template><Mono :v="r.consumer"
              /></span>
            </td>
            <td data-label="Provider">
              <span class="v"><Mono :v="r.provider" /></span>
            </td>
            <td data-label="Tag">
              <span class="v">
                <Mono :v="r.tag_text" />
                <button
                  class="small"
                  @click="
                    run(() =>
                      store.channelSetTagUnicode(r.keytag, !r.is_tag_unicode),
                    )
                  "
                >
                  {{ r.is_tag_unicode ? "hex" : "text" }}
                </button>
              </span>
            </td>
            <td data-label="State">
              <span class="v">
                <span :class="r.tone">{{ r.state }}</span>
                <span :class="r.finality === 'final' ? 'dim' : 'good'">
                  · {{ r.finality }}</span
                >
              </span>
            </td>
            <td class="act">
              <button
                v-for="a in r.actions"
                :key="a"
                class="small"
                :disabled="!r.can_sign"
                @click="queueStep(r, a)"
              >
                {{ a }}
              </button>
              <button
                v-if="r.lines.length > 1"
                class="small link"
                :aria-expanded="!!open[r.id]"
                @click="toggle(r)"
              >
                {{ open[r.id] ? "hide" : "show" }}
                {{ r.lines.length - 1 }} earlier
                {{ r.lines.length === 2 ? "line" : "lines" }}
              </button>
            </td>
          </tr>
          <template v-if="open[r.id]">
            <tr v-for="(l, i) in r.lines.slice(1)" :key="i" class="subline">
              <td data-label="Earlier line" colspan="5">
                <span class="v">
                  <span :class="l.tone">{{ l.state }}</span>
                  <span class="dim">
                    · {{ l.finality }} · {{ l.items }}
                    {{ l.items === 1 ? "txo" : "txos" }} · to height
                    {{ l.tip_height }}</span
                  >
                </span>
              </td>
            </tr>
          </template>
        </tbody>
      </table>
      <div v-if="rows.length > PAGE" class="row">
        <span class="dim">showing {{ shown.length }} of {{ rows.length }}</span>
        <button
          v-if="rows.length > shown.length"
          class="small"
          @click="limit += PAGE"
        >
          Show {{ Math.min(PAGE, rows.length - shown.length) }} more
        </button>
        <button
          v-if="rows.length > shown.length"
          class="small"
          @click="limit = rows.length"
        >
          Show all
        </button>
        <button v-if="shown.length > PAGE" class="small" @click="limit = PAGE">
          Show fewer
        </button>
      </div>
      <p v-if="rows.some((r) => r.mine && !r.can_sign)" class="dim">
        ★ = yours. Steps need a key you hold (Settings → Keys, or the embedded
        wallet).
      </p>
      <details>
        <summary>View options</summary>
        <label
          >Confirmation depth
          <input v-model="depth" placeholder="confirmation depth (10)"
        /></label>
        <Info
          text="How many confirmations before a channel state counts as final."
        />
      </details>
    </template>
    <p v-else class="dim">
      Not fetched yet. Refresh to load from Floe ({{ cfg.floe_url }}).
    </p>
  </section>
</template>
