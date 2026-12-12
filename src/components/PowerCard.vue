<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";

import { formatDuration, formatSpeed } from "../lib/format";
import { mascotState, resolveMascot } from "../lib/mascot";
import { dark } from "../lib/theme";
import { dedupeParts, nameLine, parseServerName, protocolName } from "../lib/serverName";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import MascotImage from "./MascotImage.vue";
import ServerFlag from "./ServerFlag.vue";

/**
 * The power button with the state under it: what it says, which server,
 * for how long, and the speeds. On a wide window a card with the speeds in
 * two tiles; on a phone and a TV the speeds are one line.
 */
defineProps<{ compact?: boolean }>();
const store = useAppStore();
const { t } = useI18n();

const now = ref(Date.now());
let ticker: ReturnType<typeof setInterval> | undefined;
onMounted(() => (ticker = setInterval(() => (now.value = Date.now()), 1000)));
onBeforeUnmount(() => clearInterval(ticker));

const busy = computed(() => store.status === "connecting" || store.status === "disconnecting");
const vpnOn = computed(() => store.vpnOn);
const corpOnly = computed(() => store.status === "connected" && !vpnOn.value);
const server = computed(() => {
  const active = store.connection?.serverId;
  return store.servers.find((item) => item.id === active) ?? store.selectedServer;
});
const uptime = computed(() => {
  const since = store.connection?.since;
  return store.status === "connected" && since ? formatDuration(now.value / 1000 - since) : null;
});
const serverName = computed(() => (server.value ? parseServerName(server.value.name) : null));
const subtitle = computed(() => {
  const current = server.value;
  const name = serverName.value;
  if (!current || !name) return "";
  const kind = current.protocol === "balancer" ? t("servers.protoBalancer") : protocolName(current.protocol);
  return dedupeParts([nameLine(name), kind, uptime.value]).join(" · ");
});
const error = computed(() => (store.connection?.error ? store.describe(store.connection.error) : null));
const mascot = computed(() => resolveMascot(store.settings?.mascot, store.settings?.theme));
const mascotLook = computed(() => mascotState(store.status, error.value !== null));
</script>

<template>
  <section class="card power-card" :class="{ on: vpnOn, compact }">
    <button
      class="power"
      :class="{ busy }"
      :disabled="busy || !server"
      :aria-label="vpnOn ? t('home.disconnect') : t('home.connect')"
      data-autofocus
      @click="store.toggleConnection()"
    >
      <AppIcon name="power" :size="48" />
    </button>

    <!-- The status, with the mascot beside it when one is chosen: the slot
         exists only then, so nothing moves when it is off. -->
    <div class="status-row" :class="{ 'with-mascot': mascot !== 'none' }">
      <div class="state">
        <div class="status" aria-live="polite">{{ corpOnly ? t("home.corpOnly") : t(`status.${store.status}`) }}</div>
        <div v-if="server" class="sub"><ServerFlag v-if="serverName" :name="serverName" />{{ subtitle }}</div>
        <div v-else class="sub">{{ t("home.chooseServer") }}</div>
      </div>
      <MascotImage v-if="mascot !== 'none'" :kind="mascot" :state="mascotLook" :dark="dark" />
    </div>

    <Transition name="pop">
      <p v-if="error" class="selectable error" role="alert">
        <AppIcon name="alert" :size="18" class="mt-0.5 shrink-0" />
        <span class="min-w-0 break-words">{{ error }}</span>
      </p>
    </Transition>

    <div v-if="vpnOn" class="speeds tabular-nums">
      <div class="tile down">
        <span class="label">{{ t("home.speedDown") }}</span>
        <span class="value">{{ compact ? "↓ " : "" }}{{ formatSpeed(store.traffic.downSpeed) }}</span>
      </div>
      <div class="tile up">
        <span class="label">{{ t("home.speedUp") }}</span>
        <span class="value">{{ compact ? "↑ " : "" }}{{ formatSpeed(store.traffic.upSpeed) }}</span>
      </div>
    </div>
  </section>
</template>

<style scoped>
.power-card {
  --pw: 7.75rem;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 0.875rem;
  padding: 1.625rem 1.375rem 1.25rem;
  font-size: 1rem;
}
.power-card.compact {
  --pw: 6.75rem;
  gap: 0.75rem;
  padding: 1.125rem 1rem 0.875rem;
}
.power {
  display: grid;
  place-items: center;
  flex: none;
  width: var(--pw);
  height: var(--pw);
  border: 0.5rem solid var(--color-line);
  border-radius: var(--power-radius);
  background: var(--color-raised);
  color: var(--color-muted);
  transition:
    color 0.3s,
    background-color 0.3s,
    border-color 0.3s,
    transform 0.15s;
}
.compact .power {
  border-width: 0.4375rem;
}
/* Only with a real pointer: a touch leaves :hover stuck on the button, and on
   the accent of a connected one the icon would vanish. */
@media (hover: hover) {
  .power:hover:not(:disabled) {
    color: var(--color-accent);
  }
  .on .power:hover:not(:disabled) {
    color: var(--color-accent-ink);
  }
}
.power:active:not(:disabled) {
  transform: scale(0.96);
}
.power:disabled {
  opacity: 0.6;
}
.power.busy {
  animation: pulse 1.2s ease-in-out infinite;
}
@keyframes pulse {
  50% {
    opacity: 0.45;
  }
}
.on .power {
  border-color: var(--color-accent-soft);
  background: var(--color-accent);
  color: var(--color-accent-ink);
}
.power :deep(svg) {
  width: 37%;
  height: 37%;
  stroke-width: 2;
}

.status-row {
  --mascot: 7.5rem;
  display: flex;
  align-items: center;
  justify-content: center;
  align-self: stretch;
  gap: 0.5rem;
}
.compact .status-row {
  --mascot: 6.5rem;
}
.state {
  text-align: center;
}
.with-mascot .state {
  flex: 1;
  min-width: 0;
}
/* Beside the mascot the column is narrow: a long server name stops at three
   lines instead of pushing the card down. */
.with-mascot .sub {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 3;
  overflow: hidden;
}
.status {
  font-size: 1.125rem;
  font-weight: 600;
}
.compact .status {
  font-size: 1.0625rem;
}
.sub {
  margin-top: 0.1875rem;
  color: var(--color-muted);
  font-size: 0.8125rem;
}
.error {
  display: flex;
  align-items: flex-start;
  gap: 0.5rem;
  max-width: 24rem;
  margin: 0;
  padding: 0.5rem 0.75rem;
  border-radius: var(--radius-xl);
  background: var(--color-danger-soft);
  color: var(--color-danger);
  font-size: 0.875rem;
}

.speeds {
  display: grid;
  align-self: stretch;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.625rem;
}
.tile {
  display: flex;
  flex-direction: column;
  gap: 0.125rem;
  padding: 0.625rem 0.75rem;
  border-radius: var(--radius-2xl);
  background: var(--color-bg);
}
.label {
  color: var(--color-muted);
  font-size: 0.75rem;
}
.value {
  font-size: 1rem;
  font-weight: 600;
}
.down .value {
  color: var(--color-down);
}
.up .value {
  color: var(--color-up);
}
/* Phone and TV: the speeds are one line, the arrows say which is which. */
.compact .speeds {
  display: flex;
  justify-content: center;
  gap: 1.125rem;
}
.compact .tile {
  padding: 0;
  background: none;
}
.compact .label {
  display: none;
}
.compact .value {
  font-size: 0.8125rem;
}

.tv .status-row {
  --mascot: 11.25rem;
}
.tv .power-card {
  --pw: 7.4rem;
  gap: 0.8rem;
  padding: 1.3rem 1.1rem;
}
.tv .status {
  font-size: 1.3rem;
}
.tv .sub,
.tv .compact .value {
  font-size: 0.9rem;
}
.tv .compact .value {
  font-weight: 600;
}
.tv .compact .speeds {
  gap: 1.1rem;
}
</style>
