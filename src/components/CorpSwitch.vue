<script setup lang="ts">
/**
 * A work network's switch: connects or disconnects its tunnel now (with the
 * VPN or without it, see corp_switch). Red when its tunnel is down, pulsing
 * while it connects. The hit area is 44px high, the track drawn inside it.
 */
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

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
    role="switch"
    class="switch"
    :class="[tone, { pending }]"
    :aria-checked="live"
    :aria-label="name"
    :title="live ? t('corp.disconnectNamed', { name }) : t('corp.connectNamed', { name })"
    :disabled="busy"
    @click="press"
  >
    <span class="knob" />
  </button>
</template>

<style scoped>
.switch {
  position: relative;
  flex: none;
  width: 3rem;
  height: 2.75rem;
}
.switch::before {
  content: "";
  position: absolute;
  inset: 0.375rem 0.0625rem;
  border-radius: 999px;
  background: var(--color-line);
  transition: background-color 0.2s;
}
.knob {
  position: absolute;
  top: 0.5rem;
  left: 0.1875rem;
  width: 1.5rem;
  height: 1.5rem;
  border-radius: 50%;
  background: #fff;
  box-shadow: 0 1px 2px rgb(0 0 0 / 0.25);
  transition: transform 0.2s;
}
.up::before,
.connecting::before {
  background: var(--color-accent);
}
.down::before {
  background: var(--color-danger);
}
.up .knob,
.connecting .knob,
.down .knob {
  transform: translateX(1.25rem);
}
.connecting,
.pending {
  animation: pulse 1.2s ease-in-out infinite;
}
.switch:disabled {
  opacity: 0.6;
}
@keyframes pulse {
  50% {
    opacity: 0.5;
  }
}
</style>
