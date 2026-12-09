<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "./AppIcon.vue";
import type { Routes } from "../lib/api";
import { DEFAULT_ROUTES, effectiveRoutes } from "../lib/routes";
import { useAppStore } from "../stores/app";

/**
 * Where the traffic goes now, from the routing profile: a card with the
 * three groups (the connection screen's left column), a pill (its header on
 * a wide window) or a row (a phone's and a TV's).
 */
defineProps<{ variant: "card" | "pill" | "row" }>();
const store = useAppStore();
const { t } = useI18n();

const routes = computed<Routes>(() =>
  effectiveRoutes(store.settings?.routingPreset ?? "bypassLan", store.settings?.customRoutes ?? DEFAULT_ROUTES),
);
const preset = computed(() => t(`routing.${store.settings?.routingPreset ?? "bypassLan"}`));
const GROUPS = ["local", "ru", "global"] as const;
</script>

<template>
  <section v-if="variant === 'card'" class="card summary">
    <h2>{{ t("home.trafficTo") }}</h2>
    <div v-for="group in GROUPS" :key="group" class="line">
      <span>{{ t(`routing.category.${group}`) }}</span>
      <b :class="routes[group]">{{ t(`routing.short.${routes[group]}`) }}</b>
    </div>
  </section>
  <RouterLink v-else :to="{ name: 'routing' }" class="link" :class="variant">
    <span>{{ t("home.routesLabel") }}<template v-if="variant === 'pill'">:</template></span>
    <b>{{ preset }}</b>
    <AppIcon v-if="variant === 'row'" name="chevron" :size="16" />
  </RouterLink>
</template>

<style scoped>
.summary {
  display: flex;
  flex-direction: column;
  gap: 0.625rem;
  padding: 1rem 1.125rem;
}
.summary h2 {
  margin: 0;
  color: var(--color-muted);
  font-size: 0.75rem;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
}
.line {
  display: flex;
  justify-content: space-between;
  gap: 0.75rem;
  font-size: 0.8125rem;
}
.line b {
  font-weight: 600;
}
.line b.proxy {
  color: var(--color-accent);
}
.line b.block {
  color: var(--color-danger);
}
.link {
  display: inline-flex;
  align-items: center;
  gap: 0.5rem;
  min-height: 2.75rem;
  border: 1px solid var(--color-line);
  background: var(--color-surface);
  color: var(--color-ink);
  font-size: 0.8125rem;
  text-decoration: none;
}
.link:hover {
  background: var(--color-raised);
}
.link b {
  color: var(--color-accent);
  font-weight: 600;
}
.pill {
  padding: 0 0.875rem;
  border-radius: 999px;
}
.row {
  justify-content: space-between;
  padding: 0 1rem;
  border-radius: var(--radius-2xl);
}
.row b {
  display: flex;
  align-items: center;
  gap: 0.125rem;
  margin-left: auto;
}
.row svg {
  color: var(--color-accent);
}
.tv .summary h2,
.tv .line,
.tv .link {
  font-size: 0.85rem;
}
</style>
