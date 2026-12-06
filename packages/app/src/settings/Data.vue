<script setup>
import Help from "../components/Help.vue";
import { computed, ref } from "vue";
import {
  JsConsole,
  host,
  store,
  run,
  note,
  replaceStore,
  startOver,
  download,
  fetchProvider,
  J,
  requestPersistence,
} from "../engine.js";
import Wizard from "../components/Wizard.vue";
import { devStore } from "../dev.js";

const editing = ref(null); // null | "import" | "dev" | "wipe"
const file = ref(null);
const typed = ref("");

const steps = computed(() => {
  if (editing.value === "import")
    return [{ key: "file", title: "Choose a file", ok: !!file.value }];
  if (editing.value === "dev")
    return [{ key: "confirm", title: "Confirm", ok: true }];
  return [{ key: "confirm", title: "Confirm", ok: typed.value === "delete" }];
});
const finish = async () => {
  if (editing.value === "import") {
    replaceStore(new JsConsole(await file.value.text()));
    note("imported");
    // An essentials export carries URLs, not fetched terms.
    for (const p of J(store.value.providersRowsJson()))
      if (!p.has_terms && p.base_url)
        run(() => fetchProvider(p.label, p.base_url));
  } else if (editing.value === "dev") {
    if (devStore) {
      replaceStore(
        new JsConsole(
          await (await fetch("./dev-store.json", { cache: "no-store" })).text(),
        ),
      );
      note("loaded dev-store.json");
    }
  } else {
    startOver(); // no store at all: the setup wizard runs again
  }
  file.value = null;
  typed.value = "";
};
const title = computed(
  () =>
    ({
      import: "Import data",
      dev: "Load test store",
      wipe: "Delete all data",
    })[editing.value],
);
const open = (k) => (
  (file.value = null),
  (typed.value = ""),
  (editing.value = k)
);
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Wizard
    v-if="editing"
    :title="title"
    :steps="steps"
    :finish-label="editing === 'wipe' ? 'Delete' : 'Replace'"
    :finish="finish"
    @done="editing = null"
    @cancel="editing = null"
  >
    <template #file>
      <Help>
        A file made by Export, or by <code>subbit-console export</code>.
      </Help>
      <input
        type="file"
        accept="application/json,.json"
        @change="file = $event.target.files[0]"
      />
      <p class="err">
        This replaces everything here, including keys. Export first if you need
        the current data.
      </p>
    </template>
    <template #confirm>
      <template v-if="editing === 'wipe'">
        <p class="err">
          This deletes everything in this browser, including keys. It cannot be
          undone.
        </p>
        <label
          >Type "delete" to confirm <input v-model="typed" placeholder="delete"
        /></label>
      </template>
      <p v-else>
        This replaces everything here, including keys. Export first if you need
        the current data.
      </p>
    </template>
  </Wizard>
  <section v-else>
    <h2>
      Data
      <Info
        text="Settings and keys are stored in this browser only. Export to back them up; the file contains your keys. Export essentials keeps only what nothing else can restore (keys, address book, provider URLs, settings): channels come back from the chain and terms from the providers."
      />
    </h2>
    <dl class="kv">
      <dt>Storage</dt>
      <dd>
        <template v-if="host.sessionOnly"
          ><span class="err">none: this session is not saved</span></template
        >
        <template v-else-if="host.persist === 'granted'"
          ><span class="good">persistent</span></template
        >
        <template v-else-if="host.persist === 'unsupported'"
          >not guaranteed (this browser cannot promise to keep it)</template
        >
        <template v-else>not guaranteed (the browser may clear it)</template>
        <button
          v-if="
            !host.sessionOnly &&
            host.persist !== 'granted' &&
            host.persist !== 'unsupported'
          "
          class="small"
          @click="run(requestPersistence)"
        >
          Ask to keep it
        </button>
      </dd>
    </dl>
    <div class="row">
      <button @click="download('subbit-console.json', store.toJson())">
        <Icon name="download" /><span class="lbl">Export</span>
      </button>
      <button
        @click="
          download('subbit-console-essentials.json', store.essentialsJson())
        "
      >
        <Icon name="download" /><span class="lbl">Export essentials</span>
      </button>
      <button @click="open('import')">
        <Icon name="upload" /><span class="lbl">Import…</span>
      </button>
      <button v-if="host.devStore" @click="open('dev')">
        <Icon name="flask" /><span class="lbl">Load test store…</span>
      </button>
      <button class="danger" @click="open('wipe')">
        <Icon name="x" /><span class="lbl">Delete all data…</span>
      </button>
    </div>
  </section>
</template>
