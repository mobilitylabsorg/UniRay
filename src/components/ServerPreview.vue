<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

import { api, type Server } from "../lib/api";
import { dedupeParts, nameLine, parseServerName, protocolName } from "../lib/serverName";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import ServerFlag from "./ServerFlag.vue";

/**
 * A few servers of the list, the chosen one first and then the quickest:
 * a phone's and a TV's connection screen. The whole list, with its search
 * and subscriptions, is a page of its own.
 */
const props = defineProps<{ limit: number }>();
const store = useAppStore();
const { t } = useI18n();

const selectedId = computed(() => store.selectedServer?.id ?? null);
const testing = computed(() => store.snapshot?.testing ?? false);

const shown = computed(() => {
  const alive = (server: Server) => (server.delayMs !== null && server.delayMs > 0 ? server.delayMs : Infinity);
  const rest = store.servers.filter((server) => server.id !== selectedId.value).sort((a, b) => alive(a) - alive(b));
  const first = store.selectedServer ? [store.selectedServer] : [];
  return [...first, ...rest].slice(0, props.limit);
});

function subtitle(server: Server): string {
  const kind = server.protocol === "balancer" ? t("servers.protoBalancer") : protocolName(server.protocol);
  return dedupeParts([kind, server.transport, server.security]).join(" · ");
}
function delayClass(delay: number): string {
  if (delay < 0) return "text-danger";
  if (delay < 400) return "text-accent";
  return delay < 1000 ? "text-warn" : "text-danger";
}
const select = (server: Server) => store.run(() => api.selectServer(server.id));
</script>

<template>
  <section class="panel preview">
    <div class="panel-head">
      <h2 class="panel-title">{{ t("servers.title") }}</h2>
      <button
        v-if="store.isTv"
        class="btn-outline"
        :disabled="!testing && store.servers.length === 0"
        @click="testing ? api.cancelDelayTest() : store.run(() => api.testDelays())"
      >
        <AppIcon :name="testing ? 'close' : 'zap'" :size="16" :class="testing ? 'animate-pulse' : ''" />{{ testing ? t("servers.cancelTest") : t("servers.testAllShort") }}
      </button>
      <RouterLink v-if="store.servers.length" :to="{ name: 'servers' }" class="all">
        {{ t("servers.all", { n: store.servers.length }) }}<AppIcon name="chevron" :size="14" />
      </RouterLink>
    </div>
    <div v-if="store.servers.length === 0" class="empty">
      <p>{{ t("servers.empty") }}</p>
      <RouterLink :to="{ name: 'servers' }" class="btn-outline">{{ t("servers.import") }}</RouterLink>
    </div>
    <div v-else role="radiogroup" :aria-label="t('servers.title')">
      <button
        v-for="server in shown"
        :key="server.id"
        type="button"
        role="radio"
        :aria-checked="server.id === selectedId"
        class="server"
        :class="{ sel: server.id === selectedId }"
        @click="select(server)"
      >
        <span class="dot" aria-hidden="true" />
        <span class="body">
          <span class="title"><ServerFlag :name="parseServerName(server.name)" />{{ nameLine(parseServerName(server.name)) }}</span>
          <span class="sub">{{ subtitle(server) }}</span>
        </span>
        <span v-if="server.delayMs !== null" class="ping tabular-nums" :class="delayClass(server.delayMs)">
          {{ server.delayMs < 0 ? t("servers.timeout") : `${server.delayMs} ${t("servers.ms")}` }}
        </span>
      </button>
    </div>
  </section>
</template>

<style scoped>
/* A 44px touch target that does not make the head taller than its title:
   the card's top stays as tight as the work networks'. */
.all {
  display: inline-flex;
  align-items: center;
  min-height: 2.75rem;
  margin-block: -0.75rem;
  padding: 0 0.25rem;
  border-radius: var(--radius-md);
  color: var(--color-accent);
  font-size: 0.8125rem;
  font-weight: 600;
  text-decoration: none;
}
.panel-head {
  padding-bottom: 0.75rem;
}
.panel-head .panel-title {
  flex: 1;
}
.empty {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
  padding: 0.5rem 0.625rem 0.75rem;
  color: var(--color-muted);
  font-size: 0.8125rem;
}
.empty p {
  margin: 0;
}
.server {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  width: 100%;
  min-height: 3.25rem;
  padding: 0 0.625rem;
  border-radius: var(--radius-xl);
  text-align: left;
  transition: background-color 0.15s;
}
.server:hover {
  background: var(--color-raised);
}
.server.sel {
  background: var(--color-accent-soft);
}
.dot {
  flex: none;
  box-sizing: border-box;
  width: 0.625rem;
  height: 0.625rem;
  border: 2px solid var(--color-muted);
  border-radius: 50%;
}
.sel .dot {
  border-color: var(--color-accent);
  background: var(--color-accent);
}
.body {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
}
.title {
  overflow: hidden;
  font-size: 0.875rem;
  font-weight: 500;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sel .title {
  font-weight: 600;
}
.sub {
  overflow: hidden;
  color: var(--color-muted);
  font-size: 0.75rem;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sel .sub {
  color: var(--color-ink);
}
.ping {
  flex: none;
  font-size: 0.8125rem;
  font-weight: 600;
}
.tv .panel-title {
  font-size: 1.05rem;
}
.tv .server {
  min-height: 3.4rem;
}
.tv .title {
  font-size: 1rem;
}
.tv .sub,
.tv .all {
  font-size: 0.8rem;
}
.tv .ping {
  font-size: 0.9rem;
}
</style>
