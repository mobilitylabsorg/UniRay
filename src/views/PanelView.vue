<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "../components/AppIcon.vue";
import CorpPowerButton from "../components/CorpPowerButton.vue";
import CorpReconnectButton from "../components/CorpReconnectButton.vue";
import MascotImage from "../components/MascotImage.vue";
import ToggleSwitch from "../components/ToggleSwitch.vue";
import { api } from "../lib/api";
import { hasCustomMascot } from "../lib/customMascot";
import { mascotState, resolveMascot } from "../lib/mascot";
import ServerTitle from "../components/ServerTitle.vue";
import { parseServerName } from "../lib/serverName";
import { dark } from "../lib/theme";
import { useAppStore } from "../stores/app";

/**
 * macOS: the panel under the menu bar icon (src-tauri/src/panel.rs). The
 * mascot, the state, the main switch, a switch for each work network and
 * the way to the window; nothing else.
 */
const store = useAppStore();
const { t } = useI18n();

const busy = computed(() => store.status === "connecting" || store.status === "disconnecting");
const vpnOn = computed(() => store.vpnOn);
const corpOnly = computed(() => store.status === "connected" && !vpnOn.value);
const server = computed(() => {
  const active = store.connection?.serverId;
  return store.servers.find((item) => item.id === active) ?? store.selectedServer;
});
const error = computed(() => (store.connection?.error ? store.describe(store.connection.error) : null));
/** The panel always has a face: the chosen mascot, else the cyber girl. */
const mascot = computed(() => {
  const chosen = resolveMascot(store.settings?.mascot, store.settings?.theme, hasCustomMascot.value);
  return chosen === "none" ? "cyber" : chosen;
});
const look = computed(() => mascotState(store.status, error.value !== null));
const corps = computed(() => {
  if (!store.snapshot?.corpAvailable) return [];
  const running = store.status === "disconnected" ? {} : (store.connection?.corps ?? {});
  return (store.snapshot?.corps ?? []).map((network) => ({ id: network.id, name: network.name, status: running[network.id] ?? null }));
});

const killSwitch = computed(() => Boolean(store.settings?.killSwitch || store.snapshot?.killSwitchArmed));
function setKillSwitch(on: boolean) {
  void store.run(() => api.setKillSwitch(on));
}

// The window is as tall as the panel's content.
const root = ref<HTMLElement | null>(null);
async function fit() {
  await nextTick();
  if (root.value) void api.panelHeight(Math.ceil(root.value.scrollHeight)).catch(() => {});
}
onMounted(fit);
watch([() => corps.value.length, error, () => store.snapshot !== null], fit);
</script>

<template>
  <div ref="root" class="panel-view" :class="{ on: vpnOn }">
    <div class="top">
      <MascotImage :kind="mascot" :state="look" :dark="dark" />
      <div class="min-w-0 flex-1">
        <div class="state" aria-live="polite">{{ corpOnly ? t("home.corpOnly") : t(`status.${store.status}`) }}</div>
        <div class="server"><ServerTitle v-if="server" :name="parseServerName(server.name)" /><template v-else>{{ t("home.noServer") }}</template></div>
      </div>
      <button
        class="power"
        :class="{ busy }"
        :disabled="busy || !server"
        :aria-label="vpnOn ? t('home.disconnect') : t('home.connect')"
        :title="vpnOn ? t('home.disconnect') : t('home.connect')"
        @click="store.toggleConnection()"
      >
        <AppIcon name="power" :size="24" />
      </button>
    </div>

    <p v-if="error" class="selectable error" role="alert">{{ error }}</p>

    <ul v-if="corps.length" class="corps">
      <li v-for="corp in corps" :key="corp.id">
        <div class="min-w-0 flex-1">
          <div class="truncate font-medium">{{ corp.name }}</div>
          <div class="truncate text-xs text-muted">
            <template v-if="corp.status">{{ t(`corp.state.${corp.status.state}`) }}</template>
            <template v-else>{{ t("panel.corpOff") }}</template>
          </div>
        </div>
        <CorpReconnectButton :id="corp.id" :name="corp.name" :status="corp.status" />
        <CorpPowerButton :id="corp.id" :name="corp.name" :status="corp.status" />
      </li>
    </ul>

    <div class="guard">
      <div class="min-w-0 flex-1">
        <div class="font-medium">Kill Switch</div>
        <div class="truncate text-xs text-muted">{{ t(killSwitch ? "panel.killOn" : "panel.killOff") }}</div>
      </div>
      <ToggleSwitch label="Kill Switch" :model-value="killSwitch" @update:model-value="setKillSwitch" />
    </div>

    <button type="button" class="open" @click="api.panelOpenMain()">
      {{ t("panel.open") }}<AppIcon name="external" :size="14" />
    </button>
  </div>
</template>

<style scoped>
.panel-view {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
  padding: 0.875rem;
  font-size: 0.875rem;
  user-select: none;
}
.top {
  --mascot: 4.5rem;
  display: flex;
  align-items: center;
  gap: 0.75rem;
}
.state {
  font-size: 1rem;
  font-weight: 700;
}
.on .state {
  color: var(--color-accent);
}
.server {
  overflow: hidden;
  color: var(--color-muted);
  font-size: 0.8125rem;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.power {
  display: grid;
  flex: none;
  place-items: center;
  width: 3.25rem;
  height: 3.25rem;
  border: 1px solid var(--color-line);
  border-radius: 50%;
  background: var(--color-surface);
  color: var(--color-muted);
  transition:
    color 0.3s,
    background-color 0.3s,
    border-color 0.3s,
    transform 0.15s;
}
.power:hover:not(:disabled) {
  border-color: var(--color-accent);
  color: var(--color-accent);
}
.power:active:not(:disabled) {
  transform: scale(0.95);
}
.power:disabled {
  opacity: 0.6;
}
.power.busy {
  animation: panel-pulse 1.2s ease-in-out infinite;
}
@keyframes panel-pulse {
  50% {
    opacity: 0.5;
  }
}
.on .power {
  border-color: var(--color-accent);
  background: var(--color-accent);
  color: var(--color-accent-ink);
}
.on .power:hover:not(:disabled) {
  color: var(--color-accent-ink);
}
.error {
  margin: 0;
  padding: 0.5rem 0.625rem;
  border-radius: 0.625rem;
  background: var(--color-danger-soft);
  color: var(--color-danger);
  font-size: 0.8125rem;
  user-select: text;
}
.corps {
  border-top: 1px solid var(--color-line);
}
.corps li {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-height: 3.25rem;
  border-bottom: 1px solid var(--color-line);
}
.guard {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-height: 2.75rem;
}
.open {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.375rem;
  height: 2.25rem;
  border-radius: 0.625rem;
  color: var(--color-muted);
  font-size: 0.8125rem;
  font-weight: 500;
}
.open:hover {
  background: var(--color-raised);
  color: var(--color-ink);
}
/* Corners on the scale of the latest design (UniRay — экран маршрутов):
   cards 18px, rows and small boxes 12px; the power button stays round. */
.panel-view {
  border-radius: 1.125rem;
}
.error,
.open {
  border-radius: 0.75rem;
}
</style>
