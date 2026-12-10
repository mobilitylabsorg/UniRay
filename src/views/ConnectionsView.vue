<script setup lang="ts">
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "../components/AppIcon.vue";
import SegmentedControl from "../components/SegmentedControl.vue";
import type { RuleAction } from "../lib/api";
import { connectionsOf, ruleFor, withRule, type Connection, type ConnectionRoute } from "../lib/connections";
import { formatClock } from "../lib/format";
import { ROUTE_ACTIONS } from "../lib/routes";
import { useAppStore } from "../stores/app";

/**
 * What the core has connected to lately, one row per address, each with a
 * choice of where it goes from now on: the choice becomes a rule among the
 * user's own in the routes.
 */
const store = useAppStore();
const { t } = useI18n();

/** Rows shown at once: the list is for picking, not an archive. */
const LIMIT = 200;

const query = ref("");
const all = computed(() => connectionsOf(store.logs));
const found = computed(() => {
  const q = query.value.trim().toLowerCase();
  if (!q) return all.value;
  return all.value.filter((item) => item.host.includes(q) || item.sources.some((source) => source.includes(q)));
});
const shown = computed(() => found.value.slice(0, LIMIT));
const rules = computed(() => store.settings?.customRules ?? []);

const TONES = { direct: "ink", proxy: "accent", block: "danger" } as const;
const options = computed(() => ROUTE_ACTIONS.map((value) => ({ value, label: t(`routing.short.${value}`), tone: TONES[value] })));
const ROUTE_CLASS: Record<ConnectionRoute, string> = {
  proxy: "bg-accent-soft text-accent",
  direct: "bg-raised text-ink",
  block: "bg-danger-soft text-danger",
  corp: "bg-good-soft text-good",
  other: "bg-raised text-muted",
};

/** The devices that asked, without this computer itself when others did too. */
function sources(item: Connection): string {
  const others = item.sources.filter((source) => source !== "127.0.0.1" && source !== "::1");
  return (others.length ? others : item.sources).slice(0, 2).join(", ") + (others.length > 2 ? "…" : "");
}

async function choose(item: Connection, action: RuleAction) {
  if (ruleFor(rules.value, item)?.action === action && ruleFor(rules.value, item)?.enabled) return;
  await store.saveSettings({ customRules: withRule(rules.value, item, action, crypto.randomUUID()) });
  store.toast(t("connections.ruleSaved", { host: item.host, action: t(`routing.short.${action}`) }));
}
/** Phones do not get this page; a narrow window stacks the choice under the row. */
const block = computed(() => !store.wide);
</script>

<template>
  <div class="page">
    <header class="mb-4">
      <h1 class="page-title">{{ t("connections.title") }}</h1>
      <p class="page-sub">{{ t("connections.subtitle") }}</p>
    </header>

    <div class="mb-3 flex items-center gap-3">
      <label class="relative min-w-0 flex-1">
        <AppIcon name="search" :size="16" class="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
        <input v-model="query" class="field pl-9" type="search" :placeholder="t('connections.search')" :aria-label="t('connections.search')" spellcheck="false" autocapitalize="off" />
      </label>
      <span class="shrink-0 text-xs text-muted tabular-nums">{{ t("connections.count", { n: found.length }) }}</span>
    </div>

    <p v-if="all.length === 0" class="empty">
      {{ store.status === "connected" ? t("connections.empty") : t("connections.offline") }}
    </p>
    <p v-else-if="found.length === 0" class="empty">{{ t("connections.noMatch") }}</p>

    <ul v-else class="list">
      <li v-for="item in shown" :key="item.host" class="conn" :class="{ block }">
        <div class="min-w-0 flex-1">
          <div class="flex min-w-0 items-center gap-2">
            <span class="selectable min-w-0 truncate font-mono text-[0.8125rem]">{{ item.host }}</span>
            <span class="tag shrink-0" :class="ROUTE_CLASS[item.route]">{{ t(`connections.route.${item.route}`) }}</span>
            <RouterLink v-if="ruleFor(rules, item)" to="/routing" class="tag shrink-0 bg-raised text-muted" :title="t('connections.hasRule')">
              {{ t("connections.rule") }}
            </RouterLink>
          </div>
          <div class="meta tabular-nums">
            {{ item.network }}:{{ item.port }} · {{ t("connections.times", { n: item.count }) }} · {{ sources(item) }} · {{ formatClock(item.last) }}
          </div>
        </div>
        <SegmentedControl
          :model-value="(ruleFor(rules, item)?.enabled ? ruleFor(rules, item)!.action : '') as RuleAction"
          :options="options"
          :label="t('connections.sendTo', { host: item.host })"
          :block="block"
          compact
          @update:model-value="(action: RuleAction) => choose(item, action)"
        />
      </li>
    </ul>
    <p v-if="found.length > LIMIT" class="note">{{ t("connections.truncated", { shown: LIMIT, total: found.length }) }}</p>
    <p v-if="all.length" class="note">{{ t("connections.hint") }}</p>
  </div>
</template>

<style scoped>
.list {
  border-top: 1px solid var(--color-line);
}
.conn {
  display: flex;
  align-items: center;
  gap: 0.5rem 1rem;
  padding: 0.625rem 0.25rem;
  border-bottom: 1px solid var(--color-line);
}
.conn.block {
  flex-direction: column;
  align-items: stretch;
}
.meta {
  margin-top: 0.125rem;
  overflow: hidden;
  color: var(--color-muted);
  font-size: 0.75rem;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.empty {
  padding: 2.5rem 1rem;
  color: var(--color-muted);
  font-size: 0.875rem;
  text-align: center;
}
.note {
  margin: 0.75rem 0.25rem 0;
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.45;
}
</style>
