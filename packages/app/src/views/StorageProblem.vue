<script setup>
import { t } from "../text.js";
// Shown instead of the app when the browser cannot keep data ("blocked") or
// the stored data cannot be read ("corrupt"). Nothing here writes to storage
// unless the user asks, so no choice is made for them.
import { ref } from "vue";
import {
  host,
  run,
  download,
  continueSessionOnly,
  recoverFrom,
  startOver,
} from "../engine.js";
import Icon from "../components/Icon.vue";

const typed = ref("");
const err = ref("");
const go = (fn) => run(fn, (m) => (err.value = m));
const retry = () => location.reload();
const restore = (e) =>
  go(async () => recoverFrom(await e.target.files[0].text()));
</script>

<template>
  <section v-if="host.problem === 'blocked'">
    <h2>{{ t("storage.blocked.title") }}</h2>
    <p>
      {{ t("storage.blocked.lead") }} <b>{{ t("storage.blocked.bold") }}</b
      >{{ t("storage.blocked.tail") }}
    </p>
    <p class="dim">
      {{ t("storage.blocked.advice") }}
    </p>
    <div class="row">
      <button class="primary" @click="continueSessionOnly">
        Continue without saving
      </button>
      <button @click="retry">
        <Icon name="refresh" /><span class="lbl">Try again</span>
      </button>
    </div>
  </section>

  <section v-else-if="host.problem === 'corrupt'">
    <h2>{{ t("storage.corrupt.title") }}</h2>
    <p>
      {{ t("storage.corrupt.lead") }}
      <b>{{ t("storage.corrupt.bold") }}</b
      >{{ t("storage.corrupt.tail") }}
    </p>
    <pre>{{ host.loadError }}</pre>
    <div class="row">
      <button
        class="primary"
        :disabled="!host.rawStored"
        @click="download('subbit-console-unreadable.txt', host.rawStored)"
      >
        <Icon name="download" /><span class="lbl">Download the raw data</span>
      </button>
      <button @click="retry">
        <Icon name="refresh" /><span class="lbl">Try again</span>
      </button>
    </div>
    <h3>Restore a backup</h3>
    <p class="dim">{{ t("storage.corrupt.restore") }}</p>
    <input type="file" accept="application/json,.json" @change="restore" />
    <h3>Start over</h3>
    <p class="dim">
      {{ t("storage.corrupt.startOver") }}
    </p>
    <div class="row">
      <input v-model="typed" placeholder="type delete to confirm" />
      <button class="danger" :disabled="typed !== 'delete'" @click="startOver">
        <Icon name="x" /><span class="lbl">Erase and start over</span>
      </button>
    </div>
    <p v-if="err" class="err" role="alert">{{ err }}</p>
  </section>
</template>
