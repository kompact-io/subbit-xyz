<script setup>
// How things are shown. Every choice applies at once (nothing here can break
// anything), and the engine does the rendering: these only pick its settings
// (`config::Display`), plus the app's own two (logs tab, icons only).
import Help from "../components/Help.vue";
import { store, view, prefs, run, J } from "../engine.js";
import Info from "../components/Info.vue";

const cfg = view((s) => J(s.configJson()));
const set = (patch) =>
  run(() =>
    store.value.configSetDisplayJson(
      JSON.stringify({ ...cfg.value.display, ...patch }),
    ),
  );
const setState = (patch) =>
  set({ state: { ...cfg.value.display.state, ...patch } });
const num = (e, lo, hi) =>
  Math.max(lo, Math.min(hi, Math.round(Number(e.target.value) || 0)));
</script>

<template>
  <section>
    <h2>
      Display
      <Info
        text="How numbers, times, tags and histories are shown, everywhere in the app."
      />
    </h2>

    <h3>Numbers</h3>
    <Help>
      <template #title
        ><label
          >Precision
          <input
            type="number"
            min="0"
            max="18"
            :value="cfg.display.precision"
            @change="set({ precision: num($event, 0, 18) })" /></label
      ></template>

      At most this many decimals for any amount, in any asset (rounded, trailing
      zeros dropped). An amount too small to show is written as &lt;0.001.
    </Help>
    <label
      >Notation
      <select
        :value="cfg.display.notation"
        @change="set({ notation: $event.target.value })"
      >
        <option value="plain">plain (1,234.5)</option>
        <option value="compact">compact (12.3K, 4.56M, 3e-6)</option>
      </select></label
    >

    <h3>Explorer</h3>
    <Help>
      <template #title
        ><label
          >Link transactions to
          <select
            :value="cfg.display.explorer"
            @change="set({ explorer: $event.target.value })"
          >
            <option value="cexplorer">cexplorer.io</option>
            <option value="cardanoscan">cardanoscan.io</option>
            <option value="adastat">adastat.net</option>
            <option value="none">no links</option>
          </select></label
        ></template
      >

      A step's details link its transaction there, on this network ({{
        cfg.network
      }}).
    </Help>

    <h3>Times</h3>
    <label
      >Show times
      <select
        :value="cfg.display.time"
        @change="set({ time: $event.target.value })"
      >
        <option value="auto">relative within a day, else date</option>
        <option value="relative">always relative (3m ago)</option>
        <option value="absolute">always date and time</option>
      </select></label
    >

    <Help>
      <template #title><h3>Channels</h3></template>
      What a channel's state says in the table; a * marks one not yet final.
    </Help>
    <label class="check"
      ><input
        type="checkbox"
        :checked="cfg.display.state.short_stage"
        @change="setState({ short_stage: $event.target.checked })"
      />
      short stage (● ○ ⊘ × rather than Opened, Closed, ...)</label
    >
    <label class="check"
      ><input
        type="checkbox"
        :checked="cfg.display.state.funds"
        @change="setState({ funds: $event.target.checked })"
      />
      funds</label
    >
    <label class="check"
      ><input
        type="checkbox"
        :checked="cfg.display.state.subbed"
        @change="setState({ subbed: $event.target.checked })"
      />
      subbed</label
    >
    <label class="check"
      ><input
        type="checkbox"
        :checked="cfg.display.state.currency"
        @change="setState({ currency: $event.target.checked })"
      />
      currency symbol</label
    >
    <label class="check"
      ><input
        type="checkbox"
        :checked="cfg.display.state.elapse"
        @change="setState({ elapse: $event.target.checked })"
      />
      elapse time (a closed channel)</label
    >
    <Help>
      <template #title
        ><label
          >Per page
          <input
            type="number"
            min="0"
            max="10000"
            :value="cfg.display.page_size"
            @change="set({ page_size: num($event, 0, 10000) })" /></label
      ></template>
      Channels listed at a time (0 for all).</Help
    >
    <Help>
      <template #title
        ><label
          >Confirmation depth
          <input
            type="number"
            min="0"
            max="10000"
            :value="cfg.display.confirmation_depth"
            @change="
              set({ confirmation_depth: num($event, 0, 10000) })
            " /></label
      ></template>

      Confirmations before a step counts as final, for channels whose provider's
      terms don't say.
    </Help>

    <h3>Tags</h3>
    <Help>
      <template #title
        ><label class="check"
          ><input
            type="checkbox"
            :checked="cfg.display.tags_as_text"
            @change="set({ tags_as_text: $event.target.checked })"
          />
          tags as text</label
        ></template
      >

      Shows channel tags as text rather than hex. Best effort: bytes that are
      not UTF-8 show as �, and control characters are escaped. Hex is exact.
      Each channel can still be switched on its own, in its Tag cell.
    </Help>

    <h3>Histories</h3>
    <Help>
      <template #title
        ><label class="check"
          ><input
            type="checkbox"
            :checked="cfg.display.group_repeats"
            @change="set({ group_repeats: $event.target.checked })"
          />
          group repeated steps</label
        ></template
      >

      In a channel's details, a run of the same step (many subs in a row) is one
      row you can expand. Each details view can also switch this for itself.
    </Help>

    <h3>App</h3>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.expandHelp" /> expand help by
          default</label
        ></template
      >

      Shows these explanations under every (?). Turn it off once you know your
      way around; each (?) still opens its own.
    </Help>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.showLogs" /> show logs</label
        ></template
      >

      Adds a Log tab with a record of recent events. Messages still appear
      briefly as notifications.
    </Help>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.iconsOnly" /> icons only</label
        ></template
      >

      Hides the text next to every icon, in the navbar, Settings and buttons.
      The names stay available as tooltips and to screen readers.
    </Help>
    <Help>
      <template #title
        ><label class="check"
          ><input
            type="checkbox"
            :checked="!prefs.hideStart"
            @change="prefs.hideStart = !$event.target.checked"
          />
          show getting started</label
        ></template
      >

      The checklist on Channels until a Floe, a provider and a wallet are set.
      Its × hides it.
    </Help>
  </section>
</template>
