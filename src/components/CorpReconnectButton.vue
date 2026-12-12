<script setup lang="ts">
/**
 * Starts a new session of a connected corporate network's tunnel, the VPN
 * and the other networks untouched (see corp_reconnect). Shown only while
 * the network is in the connection.
 */
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "./AppIcon.vue";
import { api, type CorpStatus } from "../lib/api";
import { useAppStore } from "../stores/app";

const props = defineProps<{ id: string; name: string; status: CorpStatus | null }>();
const store = useAppStore();
const { t } = useI18n();

const pending = ref(false);
const busy = computed(() => pending.value || store.status !== "connected");

async function press() {
  pending.value = true;
  await store.run(() => api.corpReconnect(props.id));
  pending.value = false;
}
</script>

<template>
  <button
    v-if="status"
    type="button"
    class="corp-reconnect"
    :class="{ spinning: pending || status.state === 'connecting' }"
    :disabled="busy"
    :aria-label="t('corp.reconnectNamed', { name })"
    :title="t('corp.reconnectNamed', { name })"
    @click="press"
  >
    <AppIcon name="refresh" :size="16" />
  </button>
</template>

<style scoped>
.corp-reconnect {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 2rem;
  height: 2rem;
  border-radius: 9999px;
  color: var(--color-muted);
  transition: color 0.2s;
}
.corp-reconnect:hover:not(:disabled) {
  color: var(--color-ink);
}
.corp-reconnect:disabled {
  opacity: 0.5;
}
.spinning :deep(svg) {
  animation: corp-reconnect-spin 1s linear infinite;
}
@keyframes corp-reconnect-spin {
  to {
    transform: rotate(360deg);
  }
}
@media (prefers-reduced-motion: reduce) {
  .spinning :deep(svg) {
    animation: none;
  }
}
</style>
