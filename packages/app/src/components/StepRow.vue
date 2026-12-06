<script setup>
// One step of a channel's timeline (the engine's `StepView`): collapsed to
// what changed and when, in the columns the line's header names; expanded to
// where it is on chain. Rendering only.
import Mono from "./Mono.vue";
import Icon from "./Icon.vue";
import Known from "./Known.vue";
defineProps({ s: Object });
</script>

<template>
  <details class="step" :class="s.step">
    <summary class="cols">
      <span class="what"
        ><span class="sym" :aria-label="s.step">{{ s.symbol }}</span
        ><span v-if="s.delta" class="delta">{{ s.delta }}</span
        ><span v-else class="name">{{ s.step }}</span></span
      >
      <span class="num">{{ s.amount }}</span>
      <span class="num">{{ s.subbed }}</span>
      <span class="note"
        ><template v-if="s.elapse">↩ {{ s.elapse }}</template></span
      >
      <span class="good pend" title="confirmations so far / needed">{{
        s.pending
      }}</span>
      <span class="dim when" :title="s.time_abs"><Known :v="s.time" /></span>
    </summary>
    <dl class="pairs small">
      <div class="wide">
        <dt>txo</dt>
        <dd>
          <Mono :v="s.txo" /><a
            v-if="s.tx_url"
            class="ext"
            :href="s.tx_url"
            target="_blank"
            rel="noopener noreferrer"
            title="Open in explorer"
            aria-label="Open in explorer"
            ><Icon name="external"
          /></a>
        </dd>
      </div>
      <div>
        <dt>height</dt>
        <dd><Known :v="s.height" /></dd>
      </div>
      <div>
        <dt>slot</dt>
        <dd><Known :v="s.slot" /></dd>
      </div>
      <div>
        <dt>block</dt>
        <dd>
          <Known :v="s.block"><Mono :v="s.block" /></Known>
        </dd>
      </div>
      <div>
        <dt>time</dt>
        <dd><Known :v="s.time_abs" /></dd>
      </div>
    </dl>
  </details>
</template>
