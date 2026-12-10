<script setup>
import { ref, computed } from "vue";
import {
  nav,
  host,
  store,
  view,
  run,
  note,
  J,
  short,
  entropy,
  echoDevnet,
  JsConsole,
} from "../engine.js";
import Modal from "../components/Modal.vue";

const providers = view((s) => J(s.providersJson()).filter(([, e]) => e.terms));
const ious = view((s) => J(s.iouEffectiveJson()));
const consumers = view((s) => J(s.consumersEffectiveJson()));
// A link can choose the provider; in the seeded demo the two default labels
// are ready to use without changing anything in Settings.
const seeded = (rows, label) =>
  echoDevnet && rows.some(([name]) => name === label) ? label : "";
const provider = ref(nav.dialog?.provider ?? seeded(providers.value, "echo"));
const iou = ref(seeded(ious.value, "echo-iou"));
const consumer = ref("");
const amount = ref("");
const tag = ref("");
const tagUnicode = ref(false);
const err = ref("");
const go = (fn) => run(fn, (m) => (err.value = m));

const preview = computed(() => {
  const terms = providers.value.find(([l]) => l === provider.value)?.[1].terms;
  if (!terms || !amount.value.trim()) return {};
  try {
    return {
      text: store.value.amountText(
        JSON.stringify(terms.asset),
        store.value.parseOpenAmount(provider.value, amount.value),
      ),
    };
  } catch (e) {
    return { err: e?.message ?? String(e) };
  }
});

const queue = async () => {
  const given = tag.value.trim();
  const t = given || JsConsole.newTag(entropy(8));
  const keytag = store.value.queueOpen(
    t,
    given ? tagUnicode.value : false,
    provider.value,
    iou.value,
    consumer.value || host.session?.vkh || undefined,
    store.value.parseOpenAmount(provider.value, amount.value),
  );
  note(`queued open ${short(keytag)}`);
  nav.dialog = null;
};
const close = () => (nav.dialog = null);
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <Modal title="New channel" @close="close">
    <p v-if="!providers.length" class="dim">
      Add a provider with terms first (Settings → Providers).
    </p>
    <label
      >Provider
      <select v-model="provider">
        <option value="">choose…</option>
        <option v-for="[l] in providers" :key="l" :value="l">{{ l }}</option>
      </select>
    </label>
    <label
      >IOU key
      <select v-model="iou">
        <option value="">choose…</option>
        <option v-for="[l] in ious" :key="l" :value="l">{{ l }}</option>
      </select>
    </label>
    <label
      >Consumer
      <select v-model="consumer">
        <option value="">
          {{ host.session ? "connected wallet" : "embedded wallet" }}
        </option>
        <option v-for="[l, v] in consumers" :key="l" :value="v">{{ l }}</option>
      </select>
    </label>
    <label
      >Amount
      <input v-model="amount" placeholder="amount: 5 ₳ or base units" />
    </label>
    <small v-if="preview.text" class="dim">{{ preview.text }}</small>
    <small v-else-if="preview.err" class="err">{{ preview.err }}</small>
    <label
      >Tag
      <input v-model="tag" placeholder="tag (random 8 bytes if empty)" />
    </label>
    <label class="check"
      ><input type="checkbox" v-model="tagUnicode" /> tag is text (else
      hex)</label
    >
    <Info
      text="A tag tells apart channels between the same two parties. Left empty, a random one is made."
    />
    <p v-if="err" class="err">{{ err }}</p>
    <div class="row">
      <button @click="close">Cancel</button>
      <button class="primary" :disabled="!providers.length" @click="go(queue)">
        Queue open
      </button>
    </div>
  </Modal>
</template>
