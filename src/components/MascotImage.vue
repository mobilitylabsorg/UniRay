<script setup lang="ts">
import { computed } from "vue";

import type { MascotKind, MascotState } from "../lib/mascot";

/**
 * A mascot as a picture: decorative only (empty alt, no focus), swapped for
 * the next state with a short cross-fade. The files are bundled; both come in a day and a night colouring: the cyber girl as WebP with
 * alpha (every WebView the app runs in reads it), the chibi as a vector.
 */
const props = defineProps<{ kind: Exclude<MascotKind, "none">; state: MascotState; dark: boolean }>();

const CYBER = import.meta.glob<string>("../assets/mascots/cyber-*.webp", { eager: true, query: "?url", import: "default" });
const ZEBRA = import.meta.glob<string>("../assets/mascots/zebra-*.webp", { eager: true, query: "?url", import: "default" });
const CHIBI = import.meta.glob<string>("../assets/mascots/chibi-*.svg", { eager: true, query: "?url", import: "default" });

const src = computed(() =>
  props.kind === "zebra"
    ? ZEBRA[`../assets/mascots/zebra-${props.state}.webp`]
    : props.kind === "cyber"
    ? CYBER[`../assets/mascots/cyber-${props.state}${props.dark ? "-night" : ""}.webp`]
    : CHIBI[`../assets/mascots/chibi-${props.state}-${props.dark ? "night" : "day"}.svg`],
);
</script>

<template>
  <span class="mascot" :class="kind" aria-hidden="true">
    <Transition name="fade" mode="out-in">
      <img :key="src" :src="src" alt="" draggable="false" />
    </Transition>
  </span>
</template>

<style scoped>
.mascot {
  display: block;
  width: var(--mascot, 6.5rem);
  height: var(--mascot, 6.5rem);
  flex: none;
  pointer-events: none;
}
img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: contain;
}
</style>
