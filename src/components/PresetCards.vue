<script setup lang="ts">
import { useI18n } from "vue-i18n";

import type { RoutingPreset } from "../lib/api";
import { TEMPLATES } from "../lib/routes";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";

/** The routing profiles: a list to pick one from; on a TV's connection screen
 * the three ready ones as cards, which a remote reaches more easily. */
const props = defineProps<{ hideCustom?: boolean }>();
const store = useAppStore();
const { t } = useI18n();

const presets: RoutingPreset[] = props.hideCustom ? [...TEMPLATES] : [...TEMPLATES, "custom"];
</script>

<template>
  <div v-if="!store.isTv" class="rows" role="radiogroup" :aria-label="t('routing.preset')">
    <button
      v-for="preset in presets"
      :key="preset"
      type="button"
      role="radio"
      class="prow"
      :aria-checked="store.settings?.routingPreset === preset"
      @click="store.saveSettings({ routingPreset: preset })"
    >
      <span class="radio-mark" :class="{ 'is-on': store.settings?.routingPreset === preset }">
        <AppIcon v-if="store.settings?.routingPreset === preset" name="check" :size="13" />
      </span>
      <span class="min-w-0 flex-1">
        <span class="ptitle">{{ t(`routing.${preset}`) }}</span>
        <span class="pnote">{{ t(`routing.${preset}Hint`) }}</span>
      </span>
    </button>
  </div>
  <div v-else class="presets" :class="{ three: hideCustom }">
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
.rows {
  border-top: 1px solid var(--color-line);
}
.prow {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  width: 100%;
  min-height: 3.25rem;
  padding: 0.5rem 0.25rem;
  border-bottom: 1px solid var(--color-line);
  color: var(--color-ink);
  text-align: left;
  transition: background-color 0.15s;
}
.prow:hover {
  background: var(--color-raised);
}
.ptitle {
  display: block;
  font-size: 0.875rem;
  font-weight: 600;
}
.prow[aria-checked="true"] .ptitle {
  color: var(--color-accent);
}
.pnote {
  display: block;
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.4;
}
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
