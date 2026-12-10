<script setup>
import { t } from "../text.js";
// First-run guidance: what is still missing before the first channel. It
// disappears by itself once a provider with terms and a wallet are in place.
import { computed } from "vue";
import { host, prefs, view, goSettings, J } from "../engine.js";
import Icon from "../components/Icon.vue";

const cfg = view((s) => J(s.configJson()));
const providers = view(
  (s) => J(s.providersJson()).filter(([, e]) => e.terms).length,
);
const steps = computed(() => [
  {
    done: !!cfg.value.floe_url,
    text: t("start.floe", {
      url: cfg.value.floe_url,
      network: cfg.value.network,
    }),
    go: "connections",
    label: "Change",
  },
  {
    done: providers.value > 0,
    text: t("start.provider"),
    go: "providers",
    label: "Add provider",
  },
  {
    done: !!host.session,
    text: t("start.wallet"),
    go: "wallet",
    label: "Connect wallet",
  },
]);
// Until everything is set up, or until dismissed (Settings → Display brings it back).
const show = computed(
  () => !prefs.hideStart && !steps.value.every((s) => s.done),
);
</script>

<template>
  <section v-if="show" class="start">
    <h2>
      Getting started
      <button
        type="button"
        class="quiet dismiss"
        aria-label="Hide getting started"
        title="Hide (Settings → Display brings it back)"
        @click="prefs.hideStart = true"
      >
        <Icon name="x" />
      </button>
    </h2>
    <ol class="steps-list">
      <li v-for="s in steps" :key="s.go" :class="{ done: s.done }">
        <Icon :name="s.done ? 'check' : 'circle'" />
        <span class="t">{{ s.text }}</span>
        <button v-if="!s.done" class="small" @click="goSettings(s.go)">
          {{ s.label }}
        </button>
      </li>
    </ol>
  </section>
</template>
