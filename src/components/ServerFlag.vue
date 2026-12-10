<script lang="ts">
// Square flags from flag-icons (MIT), bundled as files and shown in a circle.
// SVG rather than emoji: Windows WebView2 does not draw flag emoji.
const FLAGS = import.meta.glob<string>("../../node_modules/flag-icons/flags/1x1/*.svg", {
  eager: true,
  query: "?url",
  import: "default",
});

function flagUrl(country: string): string | null {
  return FLAGS[`../../node_modules/flag-icons/flags/1x1/${country.toLowerCase()}.svg`] ?? null;
}
</script>

<script setup lang="ts">
import { computed } from "vue";

import type { ServerName } from "../lib/serverName";
import AppIcon from "./AppIcon.vue";

/** A small round flag of the server's country, or a globe; nothing when the name has neither. */
const props = defineProps<{ name: ServerName }>();

const flag = computed(() => (props.name.country ? flagUrl(props.name.country) : null));
</script>

<template>
  <span
    v-if="flag"
    class="flag"
    :style="{ backgroundImage: `url(${flag})` }"
    :title="name.country ?? undefined"
    aria-hidden="true"
  />
  <AppIcon v-else-if="name.globe" name="globe" :size="14" class="flag-globe" />
</template>

<style scoped>
.flag {
  display: inline-block;
  flex: none;
  width: 1.05em;
  height: 1.05em;
  margin-right: 0.4em;
  border-radius: 50%;
  background: var(--color-raised) center / cover no-repeat;
  box-shadow: inset 0 0 0 1px rgb(127 127 127 / 0.22);
  vertical-align: -0.15em;
}
.flag-globe {
  display: inline-block;
  flex: none;
  margin-right: 0.4em;
  color: var(--color-muted);
  vertical-align: -0.15em;
}
</style>
