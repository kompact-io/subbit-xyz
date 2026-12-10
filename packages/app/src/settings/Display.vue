<script setup>
import { t } from "../text.js";
// How things are shown. Every choice applies at once (nothing here can break
// anything), and the engine does the rendering: these only pick its settings
// (`config::Display`), plus the app's own two (logs tab, icons only).
import Help from "../components/Help.vue";
import { store, view, prefs, run, J, duration } from "../engine.js";
import Info from "../components/Info.vue";

const cfg = view((s) => J(s.configJson()));
const choices = view((s) => s.pollChoices());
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
      <Info :text="t('display.help')" />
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

      {{ t("display.precision") }}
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

      {{ t("display.explorer", { network: cfg.network }) }}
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

    <h3>Polling</h3>
    <Help>
      <template #title
        ><label
          >Poll channels every
          <select
            :value="cfg.display.poll_secs"
            @change="set({ poll_secs: Number($event.target.value) })"
          >
            <option v-for="s in choices" :key="s" :value="s">
              {{ s ? duration(s * 1000) : "off" }}
            </option>
          </select></label
        ></template
      >

      {{ t("display.poll") }}
    </Help>

    <Help>
      <template #title><h3>Channels</h3></template>
      {{ t("display.channels") }}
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
      {{ t("display.pageSize") }}</Help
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

      {{ t("display.depth") }}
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

      {{ t("display.tags") }}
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

      {{ t("display.groupRepeats") }}
    </Help>

    <h3>App</h3>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.expandHelp" /> expand help by
          default</label
        ></template
      >

      {{ t("display.expandHelp") }}
    </Help>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.showLogs" /> show logs</label
        ></template
      >

      {{ t("display.showLogs") }}
    </Help>
    <Help>
      <template #title
        ><label class="check"
          ><input type="checkbox" v-model="prefs.iconsOnly" /> icons only</label
        ></template
      >

      {{ t("display.iconsOnly") }}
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

      {{ t("display.showStart") }}
    </Help>
  </section>
</template>
