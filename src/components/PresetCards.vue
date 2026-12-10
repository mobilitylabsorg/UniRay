<script setup lang="ts">
import { useI18n } from "vue-i18n";

import type { RoutingPreset } from "../lib/api";
import { TEMPLATES } from "../lib/routes";
import { useAppStore } from "../stores/app";

/** The routing profiles as cards: four across, two by two on a phone, the
 * three ready ones on the TV's connection screen. */
const props = defineProps<{ hideCustom?: boolean }>();
const store = useAppStore();
const { t } = useI18n();

const presets: RoutingPreset[] = props.hideCustom ? [...TEMPLATES] : [...TEMPLATES, "custom"];
</script>

<template>
  <div class="presets" :class="{ three: hideCustom }">
    <button
      v-for="preset in presets"
      :key="preset"
      type="button"
      class="preset"
      :aria-pressed="store.settings?.routingPreset === preset"
      @click="store.saveSettings({ routingPreset: preset })"
    >
      <span class="title">{{ t(`routing.${preset}`) }}</span>
      <span class="note">{{ t(`routing.${preset}Hint`) }}</span>
    </button>
  </div>
</template>

<style scoped>
.presets {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.75rem;
}
@container (min-width: 40rem) {
  .presets {
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
  .presets.three {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
}
.preset {
  /* Block, not flex: WebKit sizes a flex button by its min-height alone and
     lets a third line of the note run out of the card. */
  display: block;
  min-height: 6.5rem;
  padding: 0.875rem;
  border: 2px solid var(--color-line);
  border-radius: var(--radius-2xl);
  background: var(--color-surface);
  color: var(--color-ink);
  text-align: left;
  transition:
    border-color 0.2s,
    background-color 0.2s;
}
.preset:hover {
  border-color: color-mix(in srgb, var(--color-accent) 50%, var(--color-line));
}
.preset[aria-pressed="true"] {
  border-color: var(--color-accent);
  background: var(--color-accent-soft);
}
.title,
.note {
  display: block;
}
.title {
  margin-bottom: 0.375rem;
  font-size: 0.875rem;
  font-weight: 600;
  line-height: 1.25;
}
.note {
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.4;
}
.preset[aria-pressed="true"] .note {
  color: var(--color-ink);
}
.tv .preset {
  padding: 0.8rem 0.9rem;
}
.tv .title {
  font-size: 0.95rem;
}
.tv .note {
  font-size: 0.8rem;
}
</style>
