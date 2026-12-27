<script setup lang="ts">
import { ref } from "vue";
import { useI18n } from "vue-i18n";

import { api } from "../lib/api";
import { MASCOT_STATES, MASCOT_TYPES, mascotImages, pictureFor, preparePicture } from "../lib/customMascot";
import type { MascotState } from "../lib/mascot";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";

/** The pictures of the user's own mascot, one place for each state. */
const store = useAppStore();
const { t } = useI18n();

const input = ref<HTMLInputElement | null>(null);
const busy = ref(false);
let target: MascotState = "offline";

const title = (state: MascotState) => t(`settings.mascot${state[0].toUpperCase()}${state.slice(1)}`);

function choose(state: MascotState) {
  target = state;
  input.value?.click();
}

async function pick(event: Event) {
  const field = event.target as HTMLInputElement;
  const file = field.files?.[0];
  // The same file can be chosen again.
  field.value = "";
  if (!file) return;
  busy.value = true;
  try {
    const image = await preparePicture(file);
    await store.run(() => api.setCustomMascot(target, image));
  } catch (err) {
    store.toast(t((err as Error).message === "size" ? "settings.mascotErrorSize" : "settings.mascotErrorType"), "error");
  } finally {
    busy.value = false;
  }
}

function remove(state: MascotState) {
  void store.run(() => api.setCustomMascot(state, null));
}
</script>

<template>
  <div>
    <span class="row-hint">{{ t("settings.mascotCustomHint") }}</span>
    <input ref="input" type="file" :accept="MASCOT_TYPES" class="hidden" @change="pick" />
    <div class="places">
      <div v-for="state in MASCOT_STATES" :key="state" class="place">
        <button type="button" class="picture" :disabled="busy" :aria-label="`${title(state)}: ${t('settings.mascotPick')}`" @click="choose(state)">
          <!-- A state without its own picture shows, faded, the one it will use. -->
          <img v-if="pictureFor(mascotImages, state)" :src="pictureFor(mascotImages, state)" :class="{ borrowed: !mascotImages[state] }" alt="" draggable="false" />
          <AppIcon v-else name="plus" :size="22" />
        </button>
        <div class="place-title">{{ title(state) }}</div>
        <button v-if="mascotImages[state]" type="button" class="place-action" @click="remove(state)">{{ t("settings.mascotRemove") }}</button>
        <button v-else type="button" class="place-action" :disabled="busy" @click="choose(state)">{{ t("settings.mascotPick") }}</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.places {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.625rem;
  margin-top: 0.75rem;
}
.place {
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
}
.picture {
  display: grid;
  place-items: center;
  width: 100%;
  height: 6.5rem;
  padding: 0.5rem;
  border: 2px dashed var(--color-line);
  border-radius: var(--radius-2xl);
  color: var(--color-muted);
  transition: border-color 0.2s;
}
.picture:hover {
  border-color: var(--color-accent);
}
.picture img {
  width: 100%;
  height: 100%;
  min-height: 0;
  object-fit: contain;
}
.borrowed {
  opacity: 0.35;
}
.place-title {
  margin-top: 0.375rem;
  font-size: 0.75rem;
  font-weight: 600;
}
.place-action {
  min-height: 2.25rem;
  padding: 0 0.5rem;
  color: var(--color-accent);
  font-size: 0.75rem;
}
</style>
