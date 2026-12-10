<script setup>
import { t } from "../text.js";
// One tx (#/tx/<id>) from the engine's `txDetailJson`: its state and
// progress, what it carried (each step links to its channel), when it ended
// and why it was refused. Only this binds.
import { view, nav, J, short, tzMin } from "../engine.js";
import Mono from "../components/Mono.vue";
import Icon from "../components/Icon.vue";

// Back to where it was opened from (a channel, the Tx tab); the Tx tab if
// this page was the first one.
const back = () => (history.length > 1 ? history.back() : (nav.tx = null));
const goChannel = (keytag) => {
  nav.pick = null;
  nav.channel = keytag;
  nav.tab = "channel";
};
// Left history, or never there: say so.
const tv = view((s) => {
  try {
    return J(s.txDetailJson(nav.tx, tzMin()));
  } catch {
    return null;
  }
});
</script>

<template>
  <section class="tx-page detail">
    <div class="head">
      <button type="button" class="small link" @click="back">← Back</button>
    </div>
    <p v-if="!tv" class="dim">
      Tx <Mono :v="nav.tx" /> {{ t("txPage.notFound") }}
    </p>
    <template v-else>
      <dl class="pairs info">
        <div>
          <dt>id</dt>
          <dd>
            <Mono :v="tv.id" />
            <a
              v-if="tv.tx_url"
              class="ext"
              :href="tv.tx_url"
              target="_blank"
              rel="noopener noreferrer"
              title="Open in explorer"
              aria-label="Open in explorer"
              ><Icon name="external"
            /></a>
          </dd>
        </div>
        <div>
          <dt>state</dt>
          <dd :class="{ err: tv.stage === 'refused' }">{{ tv.state_text }}</dd>
        </div>
        <div v-if="tv.progress_text">
          <dt>progress</dt>
          <dd>{{ tv.progress_text }}</dd>
        </div>
        <div v-if="tv.at_text">
          <dt>{{ tv.stage === "refused" ? "refused at" : "final at" }}</dt>
          <dd>{{ tv.at_text }}</dd>
        </div>
        <div v-if="tv.message">
          <dt>reason</dt>
          <dd class="err">{{ tv.message }}</dd>
        </div>
      </dl>
      <h3>Steps</h3>
      <p v-if="!tv.steps.length" class="dim">{{ t("txPage.noSteps") }}</p>
      <ul v-else class="txs">
        <li v-for="(s, i) in tv.steps" :key="i">
          {{ s.step }} {{ s.amount_text ?? "" }} on
          <button
            type="button"
            class="link mono"
            :title="s.keytag"
            @click="goChannel(s.keytag)"
          >
            {{ short(s.keytag) }}
          </button>
        </li>
      </ul>
    </template>
  </section>
</template>
