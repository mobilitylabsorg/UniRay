<script setup lang="ts">
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "../components/AppIcon.vue";
import AppPickerDialog from "../components/AppPickerDialog.vue";
import PresetCards from "../components/PresetCards.vue";
import CorpNetworks from "../components/CorpNetworks.vue";
import ModalSheet from "../components/ModalSheet.vue";
import NodeTargetSelect from "../components/NodeTargetSelect.vue";
import SegmentedControl from "../components/SegmentedControl.vue";
import ToggleSwitch from "../components/ToggleSwitch.vue";
import type { RouteAction, Routes, Rule, RuleAction, RuleKind, ServiceAction } from "../lib/api";
import { appLabel, appsWithRules, withAppRules } from "../lib/apps";
import { chosenServices, SERVICE_CATEGORIES, SERVICES, type ServiceCategory } from "../lib/services";
import { DEFAULT_ROUTES, effectiveRoutes, presetOf, ROUTE_ACTIONS } from "../lib/routes";
import { useAppStore } from "../stores/app";

const store = useAppStore();
const { t } = useI18n();

const CATEGORIES: (keyof Routes)[] = ["local", "ru", "global"];
const ACTIONS: RuleAction[] = ["proxy", "direct", "block"];

const routes = computed(() =>
  effectiveRoutes(store.settings?.routingPreset ?? "bypassLan", store.settings?.customRoutes ?? DEFAULT_ROUTES),
);
const TONES = { direct: "ink", proxy: "accent", block: "danger" } as const;
const actionOptions = computed(() => ROUTE_ACTIONS.map((value) => ({ value, label: t(`routing.short.${value}`), tone: TONES[value] })));
/** A phone: the choices take the whole width under the row's title. */
const block = computed(() => !store.wide && !store.isTv);
const WORDS = { direct: "Direct", proxy: "Proxy", block: "Block" } as const;
const summary = computed(() =>
  t("routing.summary", {
    local: t(`routing.word${WORDS[routes.value.local]}`),
    ru: t(`routing.word${WORDS[routes.value.ru]}`),
    global: t(`routing.rest${WORDS[routes.value.global]}`),
  }),
);

// A choice made by hand: if the three choices make up one of the templates,
// that is the profile again, otherwise it is "custom".
function choose(category: keyof Routes, action: RouteAction) {
  const next: Routes = { ...routes.value, [category]: action };
  // Services left over from the custom profile stay asleep under a template.
  const services = chosen.value.length > 0 && store.settings?.routingPreset === "custom";
  return store.saveSettings({ routingPreset: presetOf(next, services), customRoutes: next });
}

// The ready services: a choice of its own for a known service or game. They
// belong to the custom profile, so the first choice switches to it, keeping
// the three groups as they are.
const serviceCategory = ref<ServiceCategory>("video");

// The 18+ tab opens after the user says they are of age; asked once on this
// device.
const ADULT_KEY = "uniray.adult";
function adultStored(): boolean {
  try {
    return localStorage.getItem(ADULT_KEY) === "1";
  } catch {
    return false;
  }
}
const adultOk = ref(adultStored());
const askAdult = ref(false);

function openCategory(category: ServiceCategory) {
  if (category === "adult" && !adultOk.value) {
    askAdult.value = true;
    return;
  }
  serviceCategory.value = category;
}

function confirmAdult() {
  adultOk.value = true;
  askAdult.value = false;
  try {
    localStorage.setItem(ADULT_KEY, "1");
  } catch {
    // Without storage the answer lasts until the app is closed.
  }
  serviceCategory.value = "adult";
}
const serviceRoutes = computed(() => store.settings?.serviceRoutes ?? {});
const chosen = computed(() => chosenServices(serviceRoutes.value));
const servicesShown = computed(() => SERVICES.filter((service) => service.category === serviceCategory.value));
const chosenIn = (category: ServiceCategory) => SERVICES.filter((service) => service.category === category && chosen.value.includes(service.id)).length;
/** A template is picked: the choices are kept but not applied. */
const servicesIdle = computed(() => chosen.value.length > 0 && store.settings?.routingPreset !== "custom");
const serviceOptions = computed(() => [
  { value: "default" as ServiceAction, label: t("routing.serviceDefault"), tone: "ink" as const },
  ...ROUTE_ACTIONS.map((value) => ({ value: value as ServiceAction, label: t(`routing.short.${value}`), tone: TONES[value] })),
]);

/** The catch-all of a category has no brand: its name is ours. */
const serviceName = (service: { id: string; name: string }) => service.name || t("routing.serviceAdultAll");

function chooseService(id: string, action: ServiceAction) {
  const next = { ...serviceRoutes.value };
  if (action === "default") delete next[id];
  else next[id] = action;
  const any = chosenServices(next).length > 0;
  return store.saveSettings({ serviceRoutes: next, routingPreset: presetOf(routes.value, any), customRoutes: routes.value });
}

/** Advanced node settings: the server a `proxy` category goes through. */
function chooseTarget(category: keyof Routes, target: string | null) {
  const current = store.settings?.routeTargets ?? { local: null, ru: null, global: null };
  return store.saveSettings({ routeTargets: { ...current, [category]: target } });
}

const rules = computed(() => store.settings?.customRules ?? []);

const kind = ref<RuleKind>("domain");
/** Picking apps to route by is there on Windows; elsewhere an app rule can still be typed in by hand. */
const canPickApps = computed(() => store.snapshot?.platform === "windows");
const picking = ref(false);
const placeholder = computed(() => t({ domain: "routing.valuePlaceholderDomain", ip: "routing.valuePlaceholderIp", process: "routing.valuePlaceholderApp" }[kind.value]));
async function addApps(names: string[]) {
  picking.value = false;
  await save(withAppRules(rules.value, names, action.value, () => crypto.randomUUID()));
}
const value = ref("");
const action = ref<RuleAction>("direct");

const ACTION_CLASS: Record<RuleAction, string> = {
  proxy: "bg-accent-soft text-accent",
  direct: "bg-raised text-ink",
  block: "bg-danger-soft text-danger",
};

function save(next: Rule[]) {
  return store.saveSettings({ customRules: next });
}

async function add() {
  const trimmed = value.value.trim();
  if (!trimmed) return;
  const rule: Rule = { id: crypto.randomUUID(), kind: kind.value, value: trimmed, action: action.value, enabled: true };
  await save([...rules.value, rule]);
  value.value = "";
}

function toggle(rule: Rule, enabled: boolean) {
  return save(rules.value.map((item) => (item.id === rule.id ? { ...item, enabled } : item)));
}

function remove(rule: Rule) {
  return save(rules.value.filter((item) => item.id !== rule.id));
}

function move(index: number, by: number) {
  const next = [...rules.value];
  const [rule] = next.splice(index, 1);
  next.splice(index + by, 0, rule);
  return save(next);
}
</script>

<template>
  <div v-if="store.settings" class="page routing">
    <header class="mb-4">
      <h1 class="page-title">{{ t("routing.title") }}</h1>
      <p class="page-sub">{{ t("routing.subtitle") }}</p>
    </header>

    <PresetCards class="mb-3" />

    <section class="cats" :aria-label="t('routing.categories')">
      <div v-for="category in CATEGORIES" :key="category" class="cat">
        <div class="min-w-0 flex-1">
          <div class="cat-title">{{ t(`routing.category.${category}`) }}</div>
          <div class="cat-note">{{ t(`routing.category.${category}Hint`) }}</div>
        </div>
        <SegmentedControl
          :model-value="routes[category]"
          :options="actionOptions"
          :label="t(`routing.category.${category}`)"
          :block="block"
          @update:model-value="(action: RouteAction) => choose(category, action)"
        />
        <div v-if="store.settings.advancedNodes && routes[category] === 'proxy'" class="flex basis-full items-center gap-2">
          <span class="text-xs text-muted">{{ t("nodes.through") }}</span>
          <NodeTargetSelect
            :model-value="store.settings.routeTargets?.[category] ?? null"
            :label="t('nodes.through') + ': ' + t(`routing.category.${category}`)"
            @update:model-value="(target: string | null) => chooseTarget(category, target)"
          />
        </div>
      </div>
    </section>

    <!-- Ready services, by category; closed until asked for. -->
    <details class="svc">
      <summary>
        <span class="min-w-0 flex-1">
          <span class="cat-title">{{ t("routing.services") }}</span>
          <span class="cat-note block">{{ chosen.length ? t("routing.servicesChosen", { n: chosen.length }) : t("routing.servicesNone") }}</span>
        </span>
        <AppIcon name="chevron" :size="18" class="chev shrink-0 text-muted" />
      </summary>
      <div class="svc-body">
        <p v-if="servicesIdle" class="svc-idle">
          {{ t("routing.servicesIdle") }}
          <button type="button" class="font-semibold underline" @click="store.saveSettings({ routingPreset: 'custom', customRoutes: routes })">
            {{ t("routing.servicesEnable") }}
          </button>
        </p>
        <div class="svc-tabs" role="tablist" :aria-label="t('routing.services')">
          <button
            v-for="category in SERVICE_CATEGORIES"
            :key="category"
            type="button"
            role="tab"
            :aria-selected="serviceCategory === category"
            @click="openCategory(category)"
          >
            {{ t(`routing.serviceCategories.${category}`) }}<span v-if="chosenIn(category)" class="svc-n">{{ chosenIn(category) }}</span>
          </button>
        </div>
        <ul>
          <li v-for="service in servicesShown" :key="service.id" class="svc-row" :class="{ block }">
            <span class="min-w-0 flex-1 truncate text-sm font-medium">{{ serviceName(service) }}</span>
            <SegmentedControl
              :model-value="serviceRoutes[service.id] ?? 'default'"
              :options="serviceOptions"
              :label="serviceName(service)"
              :block="block"
              compact
              @update:model-value="(action: ServiceAction) => chooseService(service.id, action)"
            />
          </li>
        </ul>
        <p class="svc-hint">{{ t("routing.servicesHint") }}</p>
      </div>
    </details>

    <Transition name="sheet">
      <ModalSheet v-if="askAdult" :title="t('routing.adultTitle')" @close="askAdult = false">
        <p class="text-sm leading-relaxed">{{ t("routing.adultText") }}</p>
        <div class="mt-4 flex flex-wrap justify-end gap-2">
          <button type="button" class="btn btn-quiet" @click="askAdult = false">{{ t("routing.adultNo") }}</button>
          <button type="button" class="btn btn-primary" @click="confirmAdult">{{ t("routing.adultYes") }}</button>
        </div>
      </ModalSheet>
    </Transition>

    <section class="result" aria-live="polite">
      <h2>{{ t("routing.summaryTitle") }}</h2>
      <p>{{ summary }}</p>
      <p v-if="routes.global === 'block'" class="extra">{{ t("routing.blockAllHint") }}</p>
      <p v-else-if="routes.global === 'direct'" class="extra">{{ t("routing.directAllHint") }}</p>
    </section>
    <p class="note">{{ t("routing.corpNote") }}</p>

    <div class="below" :class="store.snapshot?.corpAvailable ? 'xl:grid xl:grid-cols-2 xl:items-start xl:gap-x-8' : ''">
      <section v-if="store.snapshot?.corpAvailable" id="corp" class="xl:col-start-2 xl:row-span-2 xl:row-start-1">
        <CorpNetworks />
      </section>

      <section class="xl:col-start-1">
        <div class="section-title">{{ t("routing.rules") }}</div>
        <div class="card overflow-hidden">
          <!-- A new rule: what, which, where to. -->
          <div class="flex flex-wrap gap-2 p-3">
            <select v-model="kind" class="field w-24 shrink-0 px-2" :aria-label="t('routing.kind')">
              <option value="domain">{{ t("routing.domain") }}</option>
              <option value="ip">{{ t("routing.ip") }}</option>
              <option v-if="store.isDesktop" value="process">{{ t("routing.app") }}</option>
            </select>
            <input
              v-model="value"
              class="field selectable min-w-0 flex-1 basis-40 font-mono text-xs"
              :placeholder="placeholder"
              :aria-label="placeholder"
              spellcheck="false"
              autocapitalize="off"
              @keydown.enter="add"
            />
            <div class="flex min-w-0 grow gap-2 sm:grow-0">
              <select v-model="action" class="field min-w-0 flex-1 px-2 sm:w-32" :aria-label="t('routing.action')">
                <option v-for="item in ACTIONS" :key="item" :value="item">{{ t(`routing.${item}`) }}</option>
              </select>
              <button v-if="kind === 'process' && canPickApps" class="btn shrink-0" :title="t('routing.appPick')" @click="picking = true">
                <AppIcon name="plus" :size="18" /><span>{{ t("routing.appPick") }}</span>
              </button>
              <button class="btn btn-primary shrink-0" :disabled="!value.trim()" :title="t('routing.addRule')" @click="add">
                <AppIcon name="plus" :size="18" /><span class="sm:hidden">{{ t("routing.addRule") }}</span><span class="max-sm:hidden">{{ t("common.add") }}</span>
              </button>
            </div>
          </div>

          <p v-if="rules.length === 0" class="border-t border-line px-4 py-3 text-sm text-muted">{{ t("routing.noRules") }}</p>
          <TransitionGroup v-else tag="ul" name="list" class="relative divide-y divide-line border-t border-line">
            <li v-for="(rule, index) in rules" :key="rule.id" class="group flex items-center gap-3 bg-surface py-2 pr-1 pl-4">
              <ToggleSwitch
                :model-value="rule.enabled"
                :label="rule.value"
                @update:model-value="(enabled: boolean) => toggle(rule, enabled)"
              />
              <div class="flex min-w-0 flex-1 items-center gap-2 transition-opacity duration-200" :class="rule.enabled ? '' : 'opacity-50'">
                <span class="selectable min-w-0 truncate font-mono text-xs" :title="rule.value">{{ rule.kind === "process" ? appLabel(rule.value) : rule.value }}</span>
                <span v-if="rule.kind === 'process'" class="tag shrink-0 bg-raised text-muted">{{ t("routing.appTag") }}</span>
                <span class="tag shrink-0" :class="ACTION_CLASS[rule.action]">{{ t(`routing.${rule.action}`) }}</span>
              </div>
              <div class="flex shrink-0 items-center">
                <button class="icon-btn" :disabled="index === 0" :aria-label="t('routing.moveUp')" :title="t('routing.moveUp')" @click="move(index, -1)">
                  <AppIcon name="up" :size="16" />
                </button>
                <button
                  class="icon-btn"
                  :disabled="index === rules.length - 1"
                  :aria-label="t('routing.moveDown')"
                  :title="t('routing.moveDown')"
                  @click="move(index, 1)"
                >
                  <AppIcon name="down" :size="16" />
                </button>
                <button class="icon-btn" :aria-label="t('common.delete')" :title="t('common.delete')" @click="remove(rule)">
                  <AppIcon name="trash" :size="16" />
                </button>
              </div>
            </li>
          </TransitionGroup>
        </div>
        <p v-if="rules.length" class="mt-2 px-1 text-xs text-muted">{{ t("routing.rulesHint") }}</p>
        <p v-if="rules.some((rule) => rule.kind === 'process')" class="mt-1 px-1 text-xs text-muted">{{ t("routing.appHint") }}</p>
        <Transition name="sheet">
          <AppPickerDialog v-if="picking" :taken="appsWithRules(rules)" @close="picking = false" @pick="addApps" />
        </Transition>
      </section>
    </div>
  </div>
</template>

<style scoped>
.cats {
  padding: 0 0.25rem;
  border-bottom: 1px solid var(--color-line);
}
.svc {
  border-bottom: 1px solid var(--color-line);
}
.svc summary {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-height: 3.75rem;
  padding: 0.5rem 0.25rem;
  cursor: pointer;
  list-style: none;
}
.svc summary::-webkit-details-marker {
  display: none;
}
.svc summary:hover {
  background: var(--color-raised);
}
.svc .chev {
  transform: rotate(90deg);
  transition: transform 0.2s;
}
.svc[open] .chev {
  transform: rotate(-90deg);
}
.svc-body {
  padding: 0.25rem 0.25rem 0.875rem;
}
.svc-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
  margin-bottom: 0.375rem;
}
.svc-tabs button {
  display: inline-flex;
  align-items: center;
  gap: 0.375rem;
  height: 2rem;
  padding: 0 0.875rem;
  border-radius: 999px;
  color: var(--color-muted);
  font-size: 0.8125rem;
  font-weight: 500;
  transition:
    color 0.2s,
    background-color 0.2s;
}
.svc-tabs button:hover {
  color: var(--color-ink);
}
.svc-tabs button[aria-selected="true"] {
  background: var(--color-accent-soft);
  color: var(--color-accent);
  font-weight: 600;
}
.svc-n {
  min-width: 1.125rem;
  padding: 0 0.3125rem;
  border-radius: 999px;
  background: var(--color-accent);
  color: var(--color-accent-ink);
  font-size: 0.6875rem;
  line-height: 1.125rem;
  text-align: center;
}
.svc-row {
  display: flex;
  align-items: center;
  gap: 0.5rem 1rem;
  min-height: 3rem;
  padding: 0.375rem 0;
}
.svc-row + .svc-row {
  border-top: 1px solid var(--color-raised);
}
.svc-row.block {
  flex-direction: column;
  align-items: stretch;
}
.svc-hint,
.svc-idle {
  margin: 0.625rem 0 0;
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.45;
}
.svc-idle {
  margin: 0 0 0.625rem;
  padding: 0.5rem 0.75rem;
  border-radius: var(--radius-lg);
  background: var(--color-warn-soft);
  color: var(--color-warn);
}
.cat {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem 1rem;
  padding: 0.5rem 0;
  min-height: 4.75rem;
}
.cat + .cat {
  border-top: 1px solid var(--color-raised);
}
.cat-title {
  font-size: 0.9375rem;
  font-weight: 600;
}
.cat-note {
  margin-top: 0.125rem;
  color: var(--color-muted);
  font-size: 0.75rem;
}
@container (max-width: 40rem) {
  .cat {
    flex-direction: column;
    align-items: stretch;
    gap: 0.625rem;
    padding: 0.75rem 0;
  }
}
.result {
  margin-top: 0.75rem;
  padding: 0.875rem 1.125rem;
  border-radius: var(--radius-2xl);
  background: var(--color-accent-soft);
  color: var(--color-ink);
}
.result h2 {
  margin: 0 0 0.25rem;
  color: var(--color-accent);
  font-size: 0.75rem;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
}
.result p {
  margin: 0;
  font-size: 0.875rem;
  line-height: 1.45;
}
.result .extra {
  margin-top: 0.375rem;
  font-size: 0.8125rem;
}
.note {
  margin: 0.75rem 0.25rem 1.75rem;
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.45;
}
.tv .cat-note,
.tv .note,
.tv .result h2 {
  font-size: 0.8rem;
}
.tv .result p {
  font-size: 0.95rem;
}
</style>
