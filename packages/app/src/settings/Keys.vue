<script setup>
import { t } from "../text.js";
import { computed, ref } from "vue";
import { host, store, view, run, note, J, entropy, secret } from "../engine.js";
import Items from "../components/Items.vue";
import SecretCard from "../components/SecretCard.vue";
import Wizard from "../components/Wizard.vue";
import Tiles from "../components/Tiles.vue";

const labels = view((s) => J(s.keyringLabelsJson()));
const consumers = view((s) => J(s.consumersEffectiveJson()));
const ious = view((s) => J(s.iouEffectiveJson()));
const editing = ref(null); // null | "key" | "known"

// Add a key
const label = ref("");
const roles = ref({ consumer: false, iou: false, provider: false });
const source = ref("");
const hex = ref("");
const keySteps = computed(() => [
  {
    key: "key",
    title: "Key",
    ok:
      !!label.value.trim() &&
      !!source.value &&
      (source.value !== "import" || !!hex.value.trim()),
  },
]);
const sources = [
  {
    value: "generate",
    title: "Generate",
    blurb: t("keys.generate"),
  },
  {
    value: "import",
    title: "Import",
    blurb: t("keys.import"),
  },
];
const saveKey = () => {
  const flags = [roles.value.consumer, roles.value.iou, roles.value.provider];
  if (source.value === "import")
    store.value.keyringAdd(label.value.trim(), hex.value.trim(), ...flags);
  else
    secret.value = {
      what: label.value.trim(),
      hex: store.value.keyringGenerate(
        label.value.trim(),
        ...flags,
        entropy(32),
      ),
    };
  label.value = hex.value = source.value = "";
};

// Add a known consumer / iou key (no signing key held)
const kind = ref("");
const kLabel = ref("");
const kValue = ref("");
const knownSteps = computed(() => [
  {
    key: "known",
    title: "Known key",
    ok: !!kind.value && !!kLabel.value.trim() && !!kValue.value.trim(),
  },
]);
const kinds = [
  {
    value: "consumer",
    title: "Consumer",
    blurb: t("keys.known.consumer"),
  },
  {
    value: "iou",
    title: "IOU key",
    blurb: t("keys.known.iou"),
  },
];
const saveKnown = () => {
  if (kind.value === "consumer")
    store.value.consumersAdd(kLabel.value.trim(), kValue.value.trim());
  else store.value.iouAdd(kLabel.value.trim(), kValue.value.trim());
  kLabel.value = kValue.value = kind.value = "";
};

const remove = (l) => store.value.keyringRemove(l); // Items has already asked
const reveal = (l) =>
  run(() => (secret.value = { what: l, hex: store.value.keyringReveal(l) }));
const fromKey = (l) => note(`"${l}" comes from a key -- remove that instead`);
import Icon from "../components/Icon.vue";
import Info from "../components/Info.vue";
</script>

<template>
  <SecretCard />
  <Wizard
    v-if="editing === 'key'"
    title="Add key"
    :steps="keySteps"
    finish-label="Add"
    :finish="saveKey"
    @done="editing = null"
    @cancel="editing = null"
  >
    <template #key>
      <label>Label <input v-model="label" placeholder="label" /></label>
      <label class="check"
        ><input type="checkbox" v-model="roles.consumer" /> consumer</label
      >
      <label class="check"
        ><input type="checkbox" v-model="roles.iou" /> iou key</label
      >
      <label class="check"
        ><input type="checkbox" v-model="roles.provider" /> provider</label
      >
      <Tiles v-model="source" :options="sources" />
      <label v-if="source === 'import'"
        >Key (hex) <input v-model="hex" placeholder="hex key"
      /></label>
    </template>
  </Wizard>
  <Wizard
    v-else-if="editing === 'known'"
    title="Add known key"
    :steps="knownSteps"
    finish-label="Add"
    :finish="saveKnown"
    @done="editing = null"
    @cancel="editing = null"
  >
    <template #known>
      <Tiles v-model="kind" :options="kinds" />
      <label>Label <input v-model="kLabel" placeholder="label" /></label>
      <label v-if="kind"
        >{{ kind === "consumer" ? "Key hash" : "Verifying key" }}
        <input
          v-model="kValue"
          :placeholder="
            kind === 'consumer'
              ? '28-byte hex vkh'
              : '32-byte hex verifying key'
          "
        />
      </label>
      <button
        v-if="kind === 'consumer' && host.session?.vkh"
        class="small"
        @click="kValue = host.session.vkh"
      >
        Use connected wallet
      </button>
    </template>
  </Wizard>
  <template v-else>
    <section>
      <h2>
        Keys
        <Info :text="t('keys.help')" />
      </h2>
      <Items
        :list="labels"
        :text="(l) => l"
        :warn="t('keys.removeWarn')"
        @remove="(l) => run(() => remove(l))"
        v-slot="{ item }"
      >
        <button class="small" @click="reveal(item)">
          <Icon name="eye" /><span class="lbl">Reveal</span>
        </button>
      </Items>
      <div class="row">
        <button @click="editing = 'key'">
          <Icon name="plus" /><span class="lbl">Add key…</span>
        </button>
      </div>
    </section>
    <section>
      <h2>
        Known without a key
        <Info :text="t('keys.known.help')" />
      </h2>
      <h3>Consumers</h3>
      <Items
        :list="consumers"
        :warn="t('keys.known.consumerWarn')"
        :text="([l, v]) => `${l}: ${v}`"
        :copy="([, v]) => v"
        @remove="([l]) => run(() => store.consumersRemove(l) || fromKey(l))"
      />
      <h3>IOU keys</h3>
      <Items
        :list="ious"
        :warn="t('keys.known.iouWarn')"
        :text="([l, k]) => `${l}: ${k}`"
        :copy="([, k]) => k"
        @remove="([l]) => run(() => store.iouRemove(l) || fromKey(l))"
      />
      <div class="row">
        <button @click="editing = 'known'">
          <Icon name="plus" /><span class="lbl">Add known key…</span>
        </button>
      </div>
    </section>
  </template>
</template>
