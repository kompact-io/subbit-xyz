<script setup>
import { logs } from "../engine.js";
</script>
<template>
  <section id="log">
    <h2>Log</h2>
    <p v-if="!logs.length" class="dim">(empty)</p>
    <div v-for="(l, i) in logs" :key="i" :class="l.bad ? 'err' : ''">
      {{ l.at }} {{ l.msg }}
    </div>
  </section>
</template>
