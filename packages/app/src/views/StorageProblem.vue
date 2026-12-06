<script setup>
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
    <h2>This browser won't let the console keep data</h2>
    <p>
      Storage is blocked here (often a private window, or a browser setting).
      You can carry on, but <b>nothing will be saved</b>: closing this tab loses
      everything, including any keys you create.
    </p>
    <p class="dim">
      For anything you want to keep, open the console in a normal window. Or
      carry on and use Settings → Data → Export before you close.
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
    <h2>Your saved data couldn't be read</h2>
    <p>
      The console has data stored in this browser, but it is not valid.
      <b>Nothing has been changed or deleted</b>, and nothing will be saved
      until you decide below.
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
    <p class="dim">A file made by Export. It replaces the unreadable data.</p>
    <input type="file" accept="application/json,.json" @change="restore" />
    <h3>Start over</h3>
    <p class="dim">
      Erases the unreadable data and starts the setup again. Download it first
      if it might matter.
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
