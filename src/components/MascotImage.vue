<script setup lang="ts">
import { computed } from "vue";

import { mascotImages, pictureFor } from "../lib/customMascot";
import type { MascotKind, MascotState } from "../lib/mascot";

/**
 * A mascot as a picture: decorative only (empty alt, no focus), swapped for
 * the next state with a short cross-fade. The files are bundled: WebP with
 * alpha (every WebView the app runs in reads it), one colouring for day and
 * night.
 */
const props = defineProps<{ kind: Exclude<MascotKind, "none">; state: MascotState; dark: boolean }>();

const CYBER = import.meta.glob<string>("../assets/mascots/cyber-*.webp", { eager: true, query: "?url", import: "default" });
const ZEBRA = import.meta.glob<string>("../assets/mascots/zebra-*.webp", { eager: true, query: "?url", import: "default" });
const CHIBI = import.meta.glob<string>("../assets/mascots/chibi-*.webp", { eager: true, query: "?url", import: "default" });

const src = computed(() =>
  props.kind === "custom"
    ? pictureFor(mascotImages.value, props.state)
    : props.kind === "zebra"
    ? ZEBRA[`../assets/mascots/zebra-${props.state}.webp`]
    : props.kind === "cyber"
    ? CYBER[`../assets/mascots/cyber-${props.state}.webp`]
    : CHIBI[`../assets/mascots/chibi-${props.state}.webp`],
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
