<script setup lang="ts">
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "../components/AppIcon.vue";
import SegmentedControl from "../components/SegmentedControl.vue";
import type { RuleAction } from "../lib/api";
import { appsIn, connectionsOf, groupByApp, NO_APP, ofApp, ruleFor, sortByApp, withRule, type Connection, type ConnectionRoute } from "../lib/connections";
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
/** The app filter: null is every app, NO_APP the connections of no known app. */
const appFilter = ref<string | null>(null);
const sort = ref<"latest" | "app">("latest");
const grouped = ref(false);
const apps = computed(() => appsIn(all.value));
/** Only the desktop app learns which app made a connection. */
const hasApps = computed(() => apps.value.length > 0);
const found = computed(() => {
  const q = query.value.trim().toLowerCase();
  let rows = ofApp(all.value, hasApps.value ? appFilter.value : null);
  if (q) rows = rows.filter((item) => item.host.includes(q) || item.sources.some((source) => source.includes(q)) || item.apps.some((app) => app.toLowerCase().includes(q)));
  return sort.value === "app" && hasApps.value ? sortByApp(rows) : rows;
});
const shown = computed(() => found.value.slice(0, LIMIT));
/** What the list is made of: one headless section, or a section per app. */
const sections = computed(() => (grouped.value && hasApps.value ? groupByApp(shown.value) : [{ app: null as string | null, items: shown.value }]));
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

/** The app's rule of its own, as a row's action buttons show it. */
function appRule(app: string) {
  return ruleFor(rules.value, { host: app, kind: "process" });
}
async function chooseApp(app: string, action: RuleAction) {
  const rule = appRule(app);
  if (rule?.action === action && rule.enabled) return;
  await store.saveSettings({ customRules: withRule(rules.value, { host: app, kind: "process" }, action, crypto.randomUUID()) });
  store.toast(t("connections.ruleSaved", { host: app, action: t(`routing.short.${action}`) }));
}
const canAppRule = computed(() => store.isDesktop);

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

    <div v-if="hasApps" class="mb-3 flex flex-wrap items-center gap-2">
      <select v-model="appFilter" class="field w-auto max-w-[14rem]" :aria-label="t('connections.filterApp')">
        <option :value="null">{{ t("connections.allApps") }}</option>
        <option v-for="item in apps" :key="item.app" :value="item.app">{{ item.app }} ({{ item.count }})</option>
        <option :value="NO_APP">{{ t("connections.unknownApp") }}</option>
      </select>
      <select v-model="sort" class="field w-auto" :aria-label="t('connections.sortBy')">
        <option value="latest">{{ t("connections.sortLatest") }}</option>
        <option value="app">{{ t("connections.sortApp") }}</option>
      </select>
      <button type="button" class="btn" :class="{ 'bg-accent-soft text-accent': grouped }" :aria-pressed="grouped" @click="grouped = !grouped">
        {{ t("connections.groupApp") }}
      </button>
    </div>

    <p v-if="all.length === 0" class="empty">
      {{ store.status === "connected" ? t("connections.empty") : t("connections.offline") }}
    </p>
    <p v-else-if="found.length === 0" class="empty">{{ t("connections.noMatch") }}</p>

    <template v-else>
    <section v-for="section in sections" :key="section.app ?? ''">
    <div v-if="section.app !== null" class="group" :class="{ block }">
      <div class="min-w-0 flex-1 truncate text-sm font-medium" :class="{ 'text-muted': section.app === NO_APP }">
        {{ section.app === NO_APP ? t("connections.unknownApp") : section.app }}
        <span class="text-xs font-normal text-muted">· {{ section.items.length }}</span>
      </div>
      <SegmentedControl
        v-if="canAppRule && section.app !== NO_APP"
        :model-value="(appRule(section.app)?.enabled ? appRule(section.app)!.action : '') as RuleAction"
        :options="options"
        :label="t('connections.sendApp', { app: section.app })"
        :block="block"
        compact
        @update:model-value="(action: RuleAction) => chooseApp(section.app!, action)"
      />
    </div>
    <ul class="list">
      <li v-for="item in section.items" :key="item.host" class="conn" :class="{ block }">
        <div class="min-w-0 flex-1">
          <div class="flex min-w-0 items-center gap-2">
            <span class="selectable min-w-0 truncate font-mono text-[0.8125rem]">{{ item.host }}</span>
            <span class="tag shrink-0" :class="ROUTE_CLASS[item.route]">{{ t(`connections.route.${item.route}`) }}</span>
            <span v-if="hasApps && section.app === null" class="tag shrink-0 max-w-[10rem] truncate" :class="item.apps.length ? 'bg-raised text-ink' : 'bg-raised text-muted'" :title="t('connections.app')">
              {{ item.apps.length ? item.apps.slice(0, 2).join(", ") + (item.apps.length > 2 ? "…" : "") : t("connections.unknownApp") }}
            </span>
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
    </section>
    </template>
    <p v-if="found.length > LIMIT" class="note">{{ t("connections.truncated", { shown: LIMIT, total: found.length }) }}</p>
    <p v-if="all.length" class="note">{{ t("connections.hint") }}</p>
  </div>
</template>

<style scoped>
.list {
  border-top: 1px solid var(--color-line);
}
.group {
  display: flex;
  align-items: center;
  gap: 0.5rem 1rem;
  margin-top: 1rem;
  padding: 0 0.25rem 0.5rem;
}
.group.block {
  flex-direction: column;
  align-items: stretch;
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
