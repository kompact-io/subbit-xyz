<script setup>
import Help from "../components/Help.vue";
import { ref } from "vue";
import {
  host,
  store,
  view,
  run,
  note,
  J,
  short,
  goSettings,
  submitQueue,
  submitting,
} from "../engine.js";
import Mono from "../components/Mono.vue";
import { ask } from "../confirm.js";
// Dropping from the queue changes nothing on chain; it still asks.
const drop = async (what, fn, label = "Drop") => {
  if (
    await ask({
      title: label + "?",
      what,
      warn: "It leaves the queue. You can queue it again.",
      label,
    })
  )
    run(fn);
};

const cfg = view((s) => J(s.configJson()));
const q = view((s) => J(s.queueJson()));
const submit = submitQueue; // its steps and outcome: `submitting`, the log, a toast

// Provider mode: claims
const kind = ref("claim");
const keytag = ref("");
const amount = ref("");
const sig = ref("");
const many = ref("");
const reportClaims = (rows) => {
  for (const r of rows)
    note(
      r.error
        ? `${short(r.keytag)}: ${r.error}`
        : `queued ${r.queued} on ${short(r.keytag)}`,
      !!r.error,
    );
};
const queueClaim = () => {
  const n = BigInt(amount.value || 0);
  if (kind.value === "claim")
    reportClaims(J(store.value.claim(keytag.value, n, sig.value)));
  else
    note(
      `queued ${J(store.value.queueIou(kind.value === "settle", keytag.value, n, sig.value)).step}`,
    );
};
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <section>
    <h2>
      Queue
      <Info
        text="Queued opens and steps. Submit sends them with the connected wallet."
      />
    </h2>
    <p v-if="!q.open_rows.length && !q.actions.length" class="dim">
      Nothing queued. Open or change channels from the Channels tab.
    </p>
    <template v-if="q.open_rows.length">
      <table>
        <thead>
          <tr>
            <th>Opens</th>
            <th>Tag</th>
            <th>Provider</th>
            <th>Amount</th>
            <th>Close period</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in q.open_rows" :key="r.keytag">
            <td data-label="Opens">
              <span class="v"><Mono :v="r.keytag" /></span>
            </td>
            <td data-label="Tag">
              <span class="v"><Mono :v="r.tag_text" /></span>
            </td>
            <td data-label="Provider">
              <span class="v"><Mono :v="r.provider" /></span>
            </td>
            <td data-label="Amount">
              <span class="v">{{ r.amount_text }}</span>
            </td>
            <td data-label="Close period">
              <span class="v">{{ r.close_period_text }}</span>
            </td>
            <td class="act">
              <button
                class="small"
                @click="
                  drop('open ' + short(r.keytag), () =>
                    store.queueDropOpen(r.keytag),
                  )
                "
              >
                <Icon name="x" /><span class="lbl">Drop</span>
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </template>
    <template v-if="q.actions.length">
      <table>
        <thead>
          <tr>
            <th>Step</th>
            <th>Channel</th>
            <th>Amount</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in q.actions" :key="r.channel">
            <td data-label="Actions">
              <span class="v">{{ r.action }}</span>
            </td>
            <td data-label="Channel">
              <span class="v"><Mono :v="r.channel" /></span>
            </td>
            <td data-label="Amount">
              <span class="v">{{ r.amount_text ?? "" }}</span>
            </td>
            <td class="act">
              <small v-if="!r.live" class="dim"
                >channel no longer in the last refresh
              </small>
              <button
                class="small"
                @click="
                  drop('step on ' + short(r.channel), () =>
                    store.queueDropAction(r.channel),
                  )
                "
              >
                <Icon name="x" /><span class="lbl">Drop</span>
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </template>
    <template v-if="q.in_flight_rows.length">
      <Help>
        <template #title
          ><h3>Sent, not yet seen ({{ q.in_flight_rows.length }})</h3></template
        >
        Transactions this console submitted that have not yet been seen on
        chain. Each refresh clears any that made a channel txo. A tx that ends a
        channel leaves no txo to see: check it in the explorer, then forget it.
      </Help>
      <ul class="in-flight">
        <li v-for="t in q.in_flight_rows" :key="t.id">
          <Mono :v="t.id" /><a
            v-if="t.tx_url"
            class="ext"
            :href="t.tx_url"
            target="_blank"
            rel="noopener noreferrer"
            title="Open in explorer"
            aria-label="Open in explorer"
            ><Icon name="external"
          /></a>
          <button
            class="small link"
            title="Stop tracking it (nothing happens on chain)"
            @click="run(() => store.queueForgetInFlight(t.id))"
          >
            forget
          </button>
        </li>
      </ul>
    </template>
    <!-- Only what applies: nothing queued, nothing to submit or clear. -->
    <div v-if="q.open_rows.length || q.actions.length" class="row">
      <button
        class="primary"
        :disabled="submitting.busy || !host.session || !q.ready"
        :aria-busy="submitting.busy"
        @click="run(submit)"
      >
        <Icon name="send" /><span class="lbl">{{
          submitting.busy ? "Submitting…" : "Submit"
        }}</span>
      </button>
      <button
        v-if="q.open_rows.length"
        @click="
          drop(
            q.open_rows.length + ' open(s)',
            () => store.queueDropAllOpens(),
            'Clear opens',
          )
        "
      >
        <Icon name="trash" /><span class="lbl"
          >Clear opens ({{ q.open_rows.length }})</span
        >
      </button>
      <button
        v-if="q.actions.length"
        @click="
          drop(
            q.actions.length + ' step(s)',
            () => store.queueDropAllIntents(),
            'Clear steps',
          )
        "
      >
        <Icon name="trash" /><span class="lbl"
          >Clear steps ({{ q.actions.length }})</span
        >
      </button>
      <small v-if="!host.session" class="dim">
        <button class="link" @click="goSettings('wallet')">
          Connect a wallet
        </button>
        to submit.
      </small>
    </div>
    <div v-if="submitting.steps.length" class="progress" role="status">
      <ol>
        <li v-for="(p, i) in submitting.steps" :key="i" :class="{ err: p.bad }">
          {{ p.line }}
        </li>
      </ol>
      <p v-if="submitting.busy" class="dim">
        Working until it is final: this can take a few minutes. Keep this page
        open.
      </p>
    </div>
  </section>

  <section v-if="cfg.provider_mode">
    <h2>
      Provider: claim
      <Info
        text="Claim queues whichever of Sub or Settle is legal; Sub and Settle force one. Amounts here are the IOU's base units."
      />
    </h2>
    <div class="row">
      <select v-model="kind">
        <option value="claim">Claim</option>
        <option value="sub">Sub</option>
        <option value="settle">Settle</option>
      </select>
      <input v-model="keytag" placeholder="keytag" />
      <input v-model="amount" placeholder="amount" />
      <input v-model="sig" placeholder="signature (hex)" />
    </div>
    <button class="primary" @click="run(queueClaim)">
      <Icon name="plus" /><span class="lbl">Queue</span>
    </button>
    <details>
      <summary>Claim many</summary>
      <Help>
        One per line: keytag,tx_oref,amount,signature (leave tx_oref empty to
        look it up).
      </Help>
      <textarea v-model="many" rows="5"></textarea>
      <button @click="run(() => reportClaims(J(store.claimMany(many))))">
        Queue all
      </button>
    </details>
  </section>
</template>
