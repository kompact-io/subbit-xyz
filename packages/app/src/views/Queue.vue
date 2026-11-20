<script setup>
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
const result = ref("");

const submit = async () => {
  result.value = `submitted ${await store.value.submit()}`;
  note(result.value);
};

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
    <p v-if="q.in_flight.length">
      In flight:
      <template v-for="id in q.in_flight" :key="id"><Mono :v="id" /> </template>
    </p>
    <!-- Only what applies: nothing queued, nothing to submit or clear. -->
    <div v-if="q.open_rows.length || q.actions.length" class="row">
      <button
        class="primary"
        :disabled="!host.session || !q.ready"
        @click="run(submit)"
      >
        <Icon name="send" /><span class="lbl">Submit</span>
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
    <pre v-if="result">{{ result }}</pre>
  </section>

  <section v-if="cfg.provider_mode">
    <h2>Provider: claim</h2>
    <p class="dim">
      Claim queues whichever of Sub or Settle is legal; Sub and Settle force
      one. Amounts here are the IOU's base units.
    </p>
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
      <p class="dim">
        One per line: keytag,tx_oref,amount,signature (leave tx_oref empty to
        look it up).
      </p>
      <textarea v-model="many" rows="5"></textarea>
      <button @click="run(() => reportClaims(J(store.claimMany(many))))">
        Queue all
      </button>
    </details>
  </section>
</template>
