<script setup lang="ts">
/**
 * A corporate network's own power button, a small one of the main switch:
 * grey when it is not connected, pulsing while it connects, accent when up,
 * red when its tunnel is down. A press connects or disconnects it now (see
 * corp_switch), with the VPN or without it.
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
const busy = computed(() => pending.value || store.status === "connecting" || store.status === "disconnecting");
const live = computed(() => props.status !== null);
const tone = computed(() => (props.status ? props.status.state : "off"));

async function press() {
  pending.value = true;
  await store.run(() => api.corpSwitch(props.id, !live.value));
  pending.value = false;
}
</script>

<template>
  <button
    type="button"
    class="corp-power"
    :class="[tone, { busy: pending }]"
    :disabled="busy"
    :aria-pressed="live"
    :aria-label="live ? t('corp.disconnectNamed', { name }) : t('corp.connectNamed', { name })"
    :title="live ? t('corp.disconnectNamed', { name }) : t('corp.connectNamed', { name })"
    @click="press"
  >
    <AppIcon name="power" :size="18" />
  </button>
</template>

<style scoped>
.corp-power {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 2.5rem;
  height: 2.5rem;
  border-radius: 9999px;
  border: 1.5px solid var(--color-line);
  background: var(--color-surface);
  color: var(--color-muted);
  transition:
    background-color 0.2s,
    border-color 0.2s,
    color 0.2s,
    transform 0.15s;
}
.corp-power:hover:not(:disabled) {
  border-color: var(--color-accent);
  color: var(--color-accent);
}
.corp-power:active:not(:disabled) {
  transform: scale(0.92);
}
.corp-power:disabled {
  opacity: 0.6;
}
.corp-power.up {
  border-color: var(--color-accent);
  background: var(--color-accent);
  color: var(--color-bg);
}
.corp-power.up:hover:not(:disabled) {
  color: var(--color-bg);
}
.corp-power.down {
  border-color: var(--color-danger);
  color: var(--color-danger);
}
.corp-power.connecting,
.corp-power.busy {
  border-color: var(--color-accent);
  color: var(--color-accent);
  animation: corp-pulse 1.2s ease-in-out infinite;
}
@keyframes corp-pulse {
  50% {
    opacity: 0.45;
  }
}
</style>
