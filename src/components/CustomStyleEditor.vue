<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { useI18n } from "vue-i18n";

import type { CustomShape, CustomStyle, CustomTint } from "../lib/api";
import { ACCENTS, normalizeStyle, parseHex, SHAPES, TINTS } from "../lib/customStyle";
import { setAppearance } from "../lib/theme";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import SegmentedControl from "./SegmentedControl.vue";

/** The user's own theme: its colour, the backgrounds' tint and the corners. */
const store = useAppStore();
const { t } = useI18n();

const style = computed(() => normalizeStyle(store.settings?.customStyle));
const hex = ref(style.value.accent);
watch(() => style.value.accent, (accent) => (hex.value = accent));
const invalid = computed(() => parseHex(hex.value) === null);

const label = (name: string) => t(`settings.style${name}`);
const cap = (value: string) => value[0].toUpperCase() + value.slice(1);
const tints = computed(() => TINTS.map((value) => ({ value, label: label(`Tint${cap(value)}`) })));
const shapes = computed(() => SHAPES.map((value) => ({ value, label: label(`Shape${cap(value)}`) })));

function save(patch: Partial<CustomStyle>) {
  void store.saveSettings({ customStyle: { ...style.value, ...patch } });
}
/** While the picker is open the app shows the colour; it is saved at the end. */
function preview(event: Event) {
  hex.value = (event.target as HTMLInputElement).value;
  setAppearance("custom", store.settings?.colorMode, { ...style.value, accent: hex.value });
}
function commitHex() {
  const accent = parseHex(hex.value);
  if (accent) save({ accent });
  hex.value = accent ?? style.value.accent;
}
</script>

<template>
  <div class="space-y-4">
    <div>
      <div class="row-label">{{ label("Accent") }}</div>
      <span class="row-hint">{{ label("AccentHint") }}</span>
      <div class="colors" role="radiogroup" :aria-label="label('Accent')">
        <button
          v-for="color in ACCENTS"
          :key="color"
          type="button"
          role="radio"
          class="color"
          :style="{ background: color }"
          :aria-checked="style.accent === color"
          :aria-label="color"
          @click="save({ accent: color })"
        >
          <AppIcon v-if="style.accent === color" name="check" :size="16" />
        </button>
      </div>
      <div class="mt-3 flex items-center gap-2">
        <input v-if="!store.isTv" type="color" class="picker" :value="style.accent" :aria-label="label('Picker')" :title="label('Picker')" @input="preview" @change="commitHex" />
        <input
          v-model="hex"
          class="field hex"
          :class="{ 'border-danger': invalid }"
          :aria-label="label('Hex')"
          :aria-invalid="invalid"
          maxlength="7"
          autocapitalize="off"
          autocomplete="off"
          spellcheck="false"
          @change="commitHex"
          @keydown.enter="commitHex"
        />
      </div>
    </div>
    <div>
      <div class="row-label mb-2">{{ label("Tint") }}</div>
      <SegmentedControl :model-value="style.tint" :options="tints" :label="label('Tint')" block @update:model-value="(tint: CustomTint) => save({ tint })" />
    </div>
    <div>
      <div class="row-label mb-2">{{ label("Shape") }}</div>
      <SegmentedControl :model-value="style.shape" :options="shapes" :label="label('Shape')" block @update:model-value="(shape: CustomShape) => save({ shape })" />
    </div>
  </div>
</template>

<style scoped>
.colors {
  display: flex;
  flex-wrap: wrap;
  gap: 0.625rem;
  margin-top: 0.75rem;
}
.color {
  display: grid;
  place-items: center;
  width: 2.5rem;
  height: 2.5rem;
  border-radius: 50%;
  color: #fff;
}
.color :deep(svg) {
  filter: drop-shadow(0 0 1.5px #000);
}
.color[aria-checked="true"] {
  box-shadow:
    0 0 0 2px var(--color-surface),
    0 0 0 4px var(--color-ink);
}
.picker {
  flex: none;
  width: 3.5rem;
  height: 2.75rem;
  padding: 0.1875rem;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-xl);
  background: var(--color-raised);
  cursor: pointer;
}
.hex {
  width: 7.5rem;
  font-family: var(--font-mono);
}
</style>
