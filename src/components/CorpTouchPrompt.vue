<script setup lang="ts">
// A hardware key waits for a touch to sign for a corporate network's login
// (the engine's "touch" / "touched" reports, src-tauri/src/corp.rs
// `on_log`): said at the top of the window until it has signed. A key
// gives up after some 15 s, so the banner does too.
import { onBeforeUnmount, onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";

import { events } from "../lib/api";

const { t } = useI18n();

const waiting = ref<{ id: string; name: string } | null>(null);
let timer: ReturnType<typeof setTimeout> | undefined;
let unlisten: (() => void) | null = null;

onMounted(async () => {
  unlisten = await events.corpTouch((request) => {
    clearTimeout(timer);
    if (request.on) {
      waiting.value = { id: request.id, name: request.name };
      timer = setTimeout(() => (waiting.value = null), 30_000);
    } else if (waiting.value?.id === request.id) {
      waiting.value = null;
    }
  });
});
onBeforeUnmount(() => {
  unlisten?.();
  clearTimeout(timer);
});
</script>

<template>
  <div class="pointer-events-none fixed inset-x-0 top-[max(1rem,env(safe-area-inset-top))] z-50 flex justify-center px-4">
    <Transition
      enter-active-class="transition duration-300 ease-[var(--ease-out)]"
      enter-from-class="-translate-y-3 scale-95 opacity-0"
      leave-active-class="transition duration-150 ease-[var(--ease-in)]"
      leave-to-class="scale-95 opacity-0"
    >
      <div v-if="waiting" class="max-w-full rounded-xl bg-accent px-4 py-2.5 text-sm text-accent-ink shadow-lg" role="alert">
        <div class="font-medium">{{ t("corp.touchTitle") }}</div>
        <div class="text-xs opacity-90">{{ t("corp.touchText", { name: waiting.name }) }}</div>
      </div>
    </Transition>
  </div>
</template>
