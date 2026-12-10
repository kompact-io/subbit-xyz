<script setup>
import { t } from "../text.js";
// One channel as a process, on its own page (#/channel/<keytag>): who and
// what (always shown), view settings (folded), then each line's steps, newest
// first. The engine builds all of it (`ChannelDetail`, `channelDetailJson`);
// this only renders. Back returns to the list as it was (its filters are in
// the route).
import { computed, reactive, ref } from "vue";
import { host, nav, view, run, store, J, tzMin } from "../engine.js";
import { copyText } from "../copy.js";
import Mono from "../components/Mono.vue";
import Icon from "../components/Icon.vue";
import StepRow from "../components/StepRow.vue";
import Known from "../components/Known.vue";
import TxList from "../components/TxList.vue";

const back = () => (nav.tab = "channels");
const legend = ref(false);
// This view's own display settings: start from the global ones; changes
// here are for this channel only and are not stored.
const cfg = view((s) => J(s.configJson()));
const g = cfg.value.display;
const local = reactive({
  group_repeats: g.group_repeats,
  time: g.time,
  precision: g.precision,
  notation: g.notation,
});
const depth = computed(() => g.confirmation_depth || 10);
const tz = tzMin();
// The channels with this keytag: usually one; several only when the same
// keytag recurs under another consumer, provider or close period.
const matches = view((s) => {
  if (!host.fetched || !nav.channel) return [];
  try {
    return J(s.channelsWithKeytagJson(nav.channel, depth.value));
  } catch {
    return [];
  }
});
const id = computed(
  () => nav.pick ?? (matches.value.length === 1 ? matches.value[0].id : null),
);
// A refresh can drop the channel while this is open: say so, don't throw.
const d = view((s) => {
  if (!id.value) return null;
  try {
    return J(
      s.channelDetailJson(id.value, depth.value, tz, JSON.stringify(local)),
    );
  } catch (e) {
    return { error: e?.message ?? String(e) };
  }
});
// Txs that carried a step on this channel, and whether something is queued for it.
const chTxs = view((s) =>
  nav.channel
    ? J(s.channelTxsJson(nav.channel, tz))
    : { queued: false, txs: [] },
);
const txs = computed(() => chTxs.value.txs);
const queued = computed(() => chTxs.value.queued);
// Everything a client's stamp needs for this channel, in one paste.
const copySetup = () =>
  run(() =>
    copyText(store.value.stampSetup(d.value.iou_key_raw, d.value.tag_hex)),
  );
</script>

<template>
  <section class="channel-page detail">
    <div class="head">
      <button type="button" class="small link" @click="back">← Channels</button>
      <span class="head-actions">
        <button
          type="button"
          class="quiet"
          aria-label="Legend"
          title="Legend"
          :aria-expanded="legend"
          @click="legend = !legend"
        >
          <Icon name="help" />
        </button>
      </span>
    </div>
    <p v-if="!host.fetched" class="dim">
      {{ t("channel.notFetched") }}
    </p>
    <template v-else-if="!d">
      <p v-if="!matches.length" class="dim">
        {{ t("channel.noMatch") }} <Mono :v="nav.channel" />.
      </p>
      <template v-else>
        <p class="dim">{{ t("channel.pick") }}</p>
        <ul class="picks">
          <li v-for="m in matches" :key="m.id">
            <button class="small link" @click="nav.pick = m.id">
              {{ m.consumer }} → {{ m.provider }} · {{ m.state_text }}
            </button>
          </li>
        </ul>
      </template>
    </template>
    <p v-else-if="d.error" class="err">{{ d.error }}</p>
    <template v-else>
      <dl v-if="legend" class="kv legend" aria-label="Legend">
        <dt>● + − ○ ⊘</dt>
        <dd>{{ t("channel.legend.steps") }}</dd>
        <dt>↩ × †</dt>
        <dd>
          {{ t("channel.legend.ends") }}
        </dd>
        <dt>… ~</dt>
        <dd>{{ t("channel.legend.seen") }}</dd>
        <dt>+ 1.2 / − 0.3</dt>
        <dd>{{ t("channel.legend.moved") }}</dd>
        <dt>×7</dt>
        <dd>{{ t("channel.legend.run") }}</dd>
        <dt>k/n</dt>
        <dd>
          {{ t("channel.legend.pending", { n: d.confirmation_depth }) }}
        </dd>
        <dt>elapse</dt>
        <dd>{{ t("channel.legend.elapse") }}</dd>
      </dl>

      <dl class="pairs info">
        <div>
          <dt>consumer</dt>
          <dd>
            <template v-if="d.mine">★ </template
            ><template v-if="d.consumer !== d.consumer_key"
              ><Mono :v="d.consumer" :copy="d.consumer_key" /> ·
            </template>
            <Mono :v="d.consumer_key" />
          </dd>
        </div>
        <div>
          <dt>provider</dt>
          <dd>
            <template v-if="d.provider !== d.provider_key"
              ><Mono :v="d.provider" :copy="d.provider_key" /> ·
            </template>
            <Mono :v="d.provider_key" />
          </dd>
        </div>
        <div>
          <dt>iou key</dt>
          <dd>
            <template v-if="d.iou_key !== d.iou_key_raw"
              ><Mono :v="d.iou_key" :copy="d.iou_key_raw" /> ·
            </template>
            <Mono :v="d.iou_key_raw" />
          </dd>
        </div>
        <div>
          <dt>tag</dt>
          <dd>
            <template v-if="d.tag_utf8 !== d.tag_hex"
              ><Mono :v="d.tag_utf8" :copy="d.tag_hex" /> ·
            </template>
            <Mono :v="d.tag_hex" />
          </dd>
        </div>
        <div>
          <dt>asset</dt>
          <dd>{{ d.asset_text }}</dd>
        </div>
        <div>
          <dt>close period</dt>
          <dd>{{ d.close_period }}</dd>
        </div>
        <div v-if="d.delegation">
          <dt>stake key</dt>
          <dd><Mono :v="d.delegation" /></dd>
        </div>
        <div v-if="d.can.length">
          <dt>can</dt>
          <dd>{{ d.can.join(", ") }}</dd>
        </div>
      </dl>

      <div v-if="d.stamp_setup" class="stamp-setup">
        <button type="button" class="small" @click="copySetup">
          <Icon name="key" /><span class="lbl">Copy stamp setup</span>
        </button>
        <p class="dim small">
          {{ t("channel.stampSetup") }}
        </p>
      </div>

      <details class="view-settings">
        <summary class="dim">view settings</summary>
        <p class="dim small">{{ t("channel.viewSettings") }}</p>
        <label class="check"
          ><input type="checkbox" v-model="local.group_repeats" /> group
          repeated steps</label
        >
        <label
          >times
          <select v-model="local.time">
            <option value="auto">relative within a day, else date</option>
            <option value="relative">relative</option>
            <option value="absolute">date and time</option>
          </select></label
        >
        <label
          >precision
          <input
            type="number"
            min="0"
            max="18"
            v-model.number="local.precision"
        /></label>
        <label
          >notation
          <select v-model="local.notation">
            <option value="plain">plain</option>
            <option value="compact">compact (12.3K)</option>
          </select></label
        >
      </details>

      <section class="channel-txs" aria-label="Transactions">
        <h3>Transactions</h3>
        <p v-if="queued" class="dim">
          {{ t("channel.queued") }}
        </p>
        <p v-if="!txs.length" class="dim">{{ t("channel.noTxs") }}</p>
        <TxList v-else :rows="txs" :steps="false" />
      </section>

      <section
        v-for="l in d.lines"
        :key="l.number"
        class="line"
        :aria-label="`Line ${l.number}`"
      >
        <h3>
          Line {{ l.number }} <span class="dim">· {{ l.stage }}</span>
        </h3>
        <div class="cols tl-head dim" aria-hidden="true">
          <span class="what">step</span><span class="num">funds</span
          ><span class="num">subbed</span><span class="note"></span
          ><span class="pend"></span><span class="when">when</span>
        </div>
        <ol class="tl">
          <li v-for="(e, i) in l.entries" :key="i">
            <StepRow v-if="e.kind === 'step'" :s="e" />
            <details v-else class="step run" :class="e.step">
              <summary class="cols">
                <span class="what"
                  ><span class="sym">{{ e.symbol }}</span
                  ><span v-if="e.delta" class="delta">{{ e.delta }}</span
                  ><span class="count">×{{ e.count }}</span></span
                >
                <span class="num">{{ e.steps[0].amount }}</span>
                <span class="num">{{ e.steps[0].subbed }}</span>
                <span class="note"></span>
                <span class="good pend">{{ e.pending }}</span>
                <span class="dim when" :title="e.steps[0].time_abs"
                  ><Known :v="e.time"
                /></span>
              </summary>
              <ol class="tl inner">
                <li v-for="(s, j) in e.steps" :key="j"><StepRow :s="s" /></li>
              </ol>
            </details>
          </li>
        </ol>
        <p v-if="!l.open_seen" class="dim small">
          {{ t("channel.earlier") }}
        </p>
      </section>
    </template>
  </section>
</template>
