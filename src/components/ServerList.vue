<script setup lang="ts">
import { openUrl } from "@tauri-apps/plugin-opener";
import { computed, nextTick, ref, watch } from "vue";
import { useI18n } from "vue-i18n";

import { api, type Server, type Subscription } from "../lib/api";
import { formatBytes, formatDate, formatDateTime } from "../lib/format";
import {
  anyOpen,
  bestPing,
  isOpen,
  MANUAL,
  prune,
  setAll,
  validChip,
  visibleGroups,
  withCollapsed,
  type GroupMeta,
  type OpenContext,
} from "../lib/serverGroups";
import { dedupeParts, nameLine, parseServerName, protocolName, type ServerName } from "../lib/serverName";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import ImportDialog from "./ImportDialog.vue";
import ModalSheet from "./ModalSheet.vue";
import NodeEditor from "./NodeEditor.vue";
import ServerTitle from "./ServerTitle.vue";
import ShareDialog from "./ShareDialog.vue";

/**
 * The servers: added by hand and from each subscription, with search, order,
 * protocol filters, the fastest one after a ping test, and what can be done
 * with each. The right pane of the connection screen, or its lower part.
 */
defineProps<{ /** The servers tab of a TV, not part of the connection screen. */ standalone?: boolean }>();
const store = useAppStore();
const { t, locale } = useI18n();

const importing = ref(false);
/** The import dialog's starting text: a subscription from a uniray:// link. */
const importText = ref("");

watch(
  () => store.pendingImport,
  (url) => {
    if (!url) return;
    importText.value = url;
    importing.value = true;
    store.pendingImport = null;
  },
  { immediate: true },
);

function closeImport() {
  importing.value = false;
  importText.value = "";
}
const sharing = ref<Server | null>(null);
/** Advanced node settings: the server whose editor is open. */
const editingNode = ref<Server | null>(null);
const confirming = ref<{ text: string; action: () => Promise<unknown> } | null>(null);
const updating = ref(new Set<string>());
const updatingAll = ref(false);

type SortMode = "default" | "ping" | "name";
const searchQuery = ref("");
const sortBy = ref<SortMode>("default");

/** Parsed names, once per server. */
const names = computed(() => new Map<string, ServerName>(store.servers.map((server) => [server.id, parseServerName(server.name)])));
const nameOf = (server: Server): ServerName => names.value.get(server.id) ?? parseServerName(server.name);

function kindOf(protocol: string): string {
  return protocol === "balancer" ? t("servers.protoBalancer") : protocolName(protocol);
}

function subtitle(server: Server): string {
  const via = store.settings?.advancedNodes ? store.servers.find((other) => other.id === server.detour) : undefined;
  const chain = via ? [t("nodes.via", { name: nameLine(nameOf(via)) })] : [];
  return dedupeParts([...nameOf(server).details, kindOf(server.protocol), server.transport, server.security, ...chain]).join(" · ");
}

/** A filter per protocol there are servers of; none at all for just one. */
const activeFilter = ref("all");
const chips = computed(() => {
  const protocols = [...new Set(store.servers.map((server) => server.protocol))];
  if (protocols.length < 2) return [];
  return [
    { id: "all", label: t("servers.filterAll") },
    ...protocols.map((protocol) => ({ id: protocol, label: protocol === "balancer" ? t("servers.filterBalancer") : protocolName(protocol) })),
  ];
});
watch(chips, (next) => {
  if (!next.some((chip) => chip.id === activeFilter.value)) activeFilter.value = "all";
});

function sortServers(list: Server[]): Server[] {
  let filtered = list;
  if (activeFilter.value !== "all") {
    filtered = filtered.filter((server) => server.protocol === activeFilter.value);
  }
  const q = searchQuery.value.trim().toLowerCase();
  if (q) {
    filtered = filtered.filter(
      (s) => s.name.toLowerCase().includes(q) || s.protocol.toLowerCase().includes(q) || s.address.toLowerCase().includes(q),
    );
  }
  if (sortBy.value === "ping") {
    return [...filtered].sort((a, b) => {
      const aDelay = a.delayMs;
      const bDelay = b.delayMs;
      const aAlive = aDelay !== null && aDelay > 0;
      const bAlive = bDelay !== null && bDelay > 0;
      if (aAlive && bAlive) return aDelay! - bDelay!;
      if (aAlive) return -1;
      if (bAlive) return 1;
      if (aDelay === null && bDelay !== null) return -1;
      if (aDelay !== null && bDelay === null) return 1;
      return 0;
    });
  } else if (sortBy.value === "name") {
    return [...filtered].sort((a, b) => nameOf(a).title.localeCompare(nameOf(b).title));
  }
  return filtered;
}

interface Group extends GroupMeta {
  subscription: Subscription | null;
  /** The servers that pass the search and the filter. */
  servers: Server[];
  /** The best ping of the whole group. */
  best: number | null;
  name: string;
}

const filtering = computed(() => searchQuery.value.trim() !== "" || activeFilter.value !== "all");

/** Manually added servers first, then one group per subscription. */
const allGroups = computed<Group[]>(() => {
  const make = (id: string, subscription: Subscription | null, all: Server[], name: string): Group => {
    const servers = sortServers(all);
    return { id, subscription, servers, total: all.length, matches: servers.length, best: bestPing(all.map((server) => server.delayMs)), name };
  };
  const manual = store.servers.filter((server) => !server.subscriptionId);
  const result: Group[] = manual.length > 0 ? [make(MANUAL, null, manual, t("servers.manual"))] : [];
  for (const subscription of store.subscriptions) {
    result.push(make(subscription.id, subscription, store.servers.filter((server) => server.subscriptionId === subscription.id), subscription.name));
  }
  return result;
});

/** The group chips: all, then each group; none with a single group. */
const chip = ref("all");
const groupChips = computed(() =>
  allGroups.value.length > 1
    ? [{ id: "all", label: t("servers.filterAll") }, ...allGroups.value.map((group) => ({ id: group.id, label: group.id === MANUAL ? t("servers.mine") : group.name }))]
    : [],
);
watch(allGroups, (next) => {
  chip.value = validChip(chip.value, next);
  const pruned = prune(store.groupsCollapsed, next);
  if (Object.keys(pruned).length !== Object.keys(store.groupsCollapsed).length) store.setGroupsCollapsed(pruned);
});

const groups = computed(() => visibleGroups(allGroups.value, chip.value, filtering.value));

/** The group the selected server is in. */
const selectedGroup = computed(() => {
  const server = store.selectedServer;
  return server ? (server.subscriptionId ?? MANUAL) : null;
});
const openContext = computed<OpenContext>(() => ({
  groupCount: allGroups.value.length,
  selectedGroup: selectedGroup.value,
  collapsed: store.groupsCollapsed,
  chip: chip.value,
  filtering: filtering.value,
}));
const open = (group: Group) => isOpen(group, openContext.value);
const anyGroupOpen = computed(() => anyOpen(groups.value, openContext.value));

function toggleGroup(group: Group, value = open(group)) {
  // The click closes an open group and opens a closed one; while a search
  // or a chip decides, the choice is saved for when it is gone.
  store.setGroupsCollapsed(withCollapsed(store.groupsCollapsed, group.id, value));
}
function toggleAll() {
  chip.value = "all";
  store.setGroupsCollapsed(setAll(allGroups.value, anyGroupOpen.value));
}
/** Left closes a group, Right opens it (the D-pad, the keyboard). */
function onHeaderKey(event: KeyboardEvent, group: Group) {
  const isOpenNow = open(group);
  if ((event.key === "ArrowLeft" && isOpenNow) || (event.key === "ArrowRight" && !isOpenNow)) {
    event.preventDefault();
    event.stopPropagation();
    toggleGroup(group, event.key === "ArrowLeft");
  }
}

/** The "now" row: to the server the connection really runs on (auto-failover
 * may have moved it off the chosen one), else the selected one; opens its group. */
const current = computed(() => {
  const live = store.vpnOn ? store.connection?.serverId : null;
  return store.servers.find((server) => server.id === live) ?? store.selectedServer;
});
async function showCurrent() {
  const server = current.value;
  if (!server) return;
  const id = server.subscriptionId ?? MANUAL;
  searchQuery.value = "";
  activeFilter.value = "all";
  if (chip.value !== "all" && chip.value !== id) chip.value = "all";
  store.setGroupsCollapsed(withCollapsed(store.groupsCollapsed, id, false));
  await nextTick();
  const row = document.getElementById(`server-${server.id}`);
  row?.scrollIntoView({ block: "center", behavior: "smooth" });
  row?.querySelector<HTMLElement>("button")?.focus({ preventScroll: true });
}

const fastestServer = computed<Server | null>(() => {
  const alive = store.servers.filter((s) => s.delayMs !== null && s.delayMs > 0);
  if (alive.length === 0) return null;
  return alive.reduce((best, cur) => (cur.delayMs! < best.delayMs! ? cur : best));
});

const selectedId = computed(() => store.selectedServer?.id ?? null);
const testing = computed(() => store.snapshot?.testing ?? false);

function delayClass(delay: number): string {
  if (delay < 0) return "text-danger";
  if (delay < 400) return "text-accent";
  return delay < 1000 ? "text-warn" : "text-danger";
}

function usage(subscription: Subscription): string | null {
  const info = subscription.userInfo;
  if (!info) return null;
  const used = formatBytes(info.upload + info.download);
  return info.total > 0 ? t("servers.traffic", { used, total: formatBytes(info.total) }) : t("servers.trafficUnlimited", { used });
}

/** How much of the traffic limit is used, 0..1; null when unlimited. */
function usedShare(subscription: Subscription): number | null {
  const info = subscription.userInfo;
  if (!info || info.total <= 0) return null;
  return Math.min(1, (info.upload + info.download) / info.total);
}

function expiry(subscription: Subscription): { text: string; expired: boolean } | null {
  const expire = subscription.userInfo?.expire;
  if (!expire) return null;
  const expired = expire * 1000 < Date.now();
  const date = formatDate(expire, locale.value);
  return { text: t(expired ? "servers.expired" : "servers.expires", { date }), expired };
}

function updated(subscription: Subscription): string {
  return subscription.updatedAt
    ? t("servers.updated", { date: formatDateTime(subscription.updatedAt, locale.value) })
    : t("servers.never");
}

/** "Testing… 148/563" while a test of several servers runs. */
const testProgress = computed(() => {
  const snapshot = store.snapshot;
  if (!testing.value) return "";
  return snapshot && snapshot.testTotal > 1
    ? t("servers.testingProgress", { done: snapshot.testDone, total: snapshot.testTotal })
    : t("servers.testing");
});

function testAll() {
  return store.run(() => api.testDelays());
}

function select(server: Server) {
  return store.run(() => api.selectServer(server.id));
}

async function update(subscription: Subscription) {
  updating.value.add(subscription.id);
  await store.run(() => api.updateSubscription(subscription.id));
  updating.value.delete(subscription.id);
}

function askDeleteServer(server: Server) {
  confirming.value = {
    text: t("servers.deleteConfirm", { name: nameLine(nameOf(server)) }),
    action: () => api.deleteServers([server.id]),
  };
}

function askDeleteSubscription(subscription: Subscription) {
  confirming.value = {
    text: t("servers.deleteSubscription", { name: subscription.name }),
    action: () => api.deleteSubscription(subscription.id),
  };
}

async function selectFastest() {
  const fastest = fastestServer.value;
  if (fastest) {
    await select(fastest);
    store.toast(t("servers.fastestSelected", { name: nameLine(nameOf(fastest)), delay: fastest.delayMs }));
  }
}

async function updateAll() {
  if (updatingAll.value || store.subscriptions.length === 0) return;
  updatingAll.value = true;
  for (const sub of store.subscriptions) {
    updating.value.add(sub.id);
  }
  try {
    await store.run(() => api.updateAllSubscriptions());
  } finally {
    updating.value.clear();
    updatingAll.value = false;
  }
}

async function confirm() {
  const pending = confirming.value;
  confirming.value = null;
  if (pending) await store.run(pending.action);
}
</script>

<template>
  <section id="server-list" class="panel list" :class="{ standalone }">
    <div class="panel-head list-head">
      <h2 class="panel-title">{{ t("servers.title") }}</h2>
      <button
        v-if="allGroups.length > 1"
        class="btn-outline"
        :aria-label="anyGroupOpen ? t('servers.collapseAll') : t('servers.expandAll')"
        :title="anyGroupOpen ? t('servers.collapseAll') : t('servers.expandAll')"
        @click="toggleAll"
      >
        <AppIcon :name="anyGroupOpen ? 'collapse' : 'expand'" :size="16" />
        <span class="max-[560px]:hidden">{{ anyGroupOpen ? t("servers.collapseAll") : t("servers.expandAll") }}</span>
      </button>
      <button
        v-if="store.subscriptions.length > 1"
        class="btn-outline"
        :disabled="updatingAll"
        :aria-label="t('servers.updateAll')"
        :title="t('servers.updateAll')"
        @click="updateAll"
      >
        <AppIcon name="refresh" :size="16" :class="updatingAll ? 'animate-spin' : ''" />
        <span class="max-[560px]:hidden">{{ t("servers.updateAll") }}</span>
      </button>
      <button
        class="btn-outline"
        :disabled="!testing && store.servers.length === 0"
        :aria-label="testing ? t('servers.cancelTest') : t('servers.testAll')"
        :title="testing ? t('servers.cancelTest') : t('servers.testAll')"
        @click="testing ? api.cancelDelayTest() : testAll()"
      >
        <AppIcon :name="testing ? 'close' : 'zap'" :size="16" :class="testing ? 'animate-pulse' : ''" />
        <span class="max-[480px]:hidden">{{ testing ? t("servers.cancelTest") : t("servers.testAllShort") }}</span>
      </button>
      <span v-if="testing" class="text-muted text-sm tabular-nums" aria-live="polite">{{ testProgress }}</span>
      <button class="btn-outline add" @click="importing = true">
        <AppIcon name="plus" :size="16" />{{ t("servers.import") }}
      </button>
    </div>

    <!-- The chosen server, pinned: one tap to its group. -->
    <button v-if="current" type="button" class="now" @click="showCurrent">
      <span class="dot on" aria-hidden="true" />
      <span class="body">
        <span class="now-label">{{ store.vpnOn ? t("servers.nowConnected") : t("servers.now") }}</span>
        <span class="row-title"><ServerTitle :name="nameOf(current)" /></span>
      </span>
      <span v-if="current.delayMs !== null" class="ping tabular-nums" :class="current.delayMs < 0 ? 'text-danger' : delayClass(current.delayMs)">
        {{ current.delayMs < 0 ? t("servers.timeout") : `${current.delayMs} ${t("servers.ms")}` }}
      </span>
      <AppIcon name="down" :size="16" class="shrink-0 text-muted" />
    </button>

    <div v-if="groupChips.length" class="chips" role="radiogroup" :aria-label="t('servers.groupFilter')">
      <button
        v-for="item in groupChips"
        :key="item.id"
        type="button"
        role="radio"
        :aria-checked="chip === item.id"
        class="chip"
        :class="{ on: chip === item.id }"
        @click="chip = item.id"
      >
        {{ item.label }}
      </button>
    </div>

    <div v-if="store.servers.length > 3" class="toolbar">
      <label class="search">
        <AppIcon name="search" :size="20" class="shrink-0" />
        <input
          v-model="searchQuery"
          data-server-search
          :placeholder="t('servers.searchPlaceholder')"
          :aria-label="t('servers.searchPlaceholder')"
          spellcheck="false"
          autocapitalize="off"
        />
        <button v-if="searchQuery" type="button" class="clear" :aria-label="t('common.clear')" @click="searchQuery = ''">
          <AppIcon name="close" :size="16" />
        </button>
      </label>
      <select v-model="sortBy" class="sort" :aria-label="t('servers.sort')">
        <option value="default">{{ t("servers.sortDefault") }}</option>
        <option value="ping">{{ t("servers.sortPing") }}</option>
        <option value="name">{{ t("servers.sortName") }}</option>
      </select>
    </div>

    <div v-if="chips.length" class="chips" role="radiogroup" :aria-label="t('servers.filter')">
      <button
        v-for="chip in chips"
        :key="chip.id"
        type="button"
        role="radio"
        :aria-checked="activeFilter === chip.id"
        class="chip"
        :class="{ on: activeFilter === chip.id }"
        @click="activeFilter = chip.id"
      >
        {{ chip.label }}
      </button>
    </div>

    <!-- The fastest server after a ping test, one click away. -->
    <Transition name="pop">
      <div v-if="fastestServer && fastestServer.id !== selectedId" class="best">
        <AppIcon name="zap" :size="16" class="shrink-0 text-accent" />
        <span class="text-muted">{{ t("servers.fastest") }}</span>
        <b class="min-w-0 truncate font-medium" :title="fastestServer.name">{{ nameLine(nameOf(fastestServer)) }}</b>
        <span class="tabular-nums text-muted">{{ fastestServer.delayMs }} {{ t("servers.ms") }}</span>
        <button class="pick" @click="selectFastest">{{ t("servers.select") }}</button>
      </div>
    </Transition>

    <div v-if="store.servers.length === 0 && store.subscriptions.length === 0" class="empty card">
      <AppIcon name="server" :size="32" class="text-muted" />
      <div class="font-medium">{{ t("servers.empty") }}</div>
      <p class="max-w-sm text-sm text-muted">{{ t("servers.emptyHint") }}</p>
    </div>
    <p v-else-if="groups.length === 0" class="text-muted">{{ t("servers.nothingFound") }}</p>

    <section v-for="group in groups" :id="`group-${group.id}`" :key="group.id" class="group">
      <!-- The header stays at the top while its group scrolls; it is one
           button (chevron, name, count, best ping) with the group's actions
           beside it. -->
      <div class="group-head" :class="{ shut: !open(group) }">
        <button
          type="button"
          class="toggle"
          :aria-expanded="open(group)"
          :aria-controls="`rows-${group.id}`"
          @click="toggleGroup(group)"
          @keydown="onHeaderKey($event, group)"
        >
          <AppIcon name="chevron" :size="16" class="chev" :class="{ turned: open(group) }" />
          <h2 class="name"><span class="truncate">{{ group.name }}</span></h2>
          <span class="count">{{ group.total }}</span>
          <span v-if="group.best !== null" class="best-ping tabular-nums" :class="delayClass(group.best)">{{ group.best }} {{ t("servers.ms") }}</span>
        </button>
        <template v-if="group.subscription">
          <button
            v-if="group.subscription.supportUrl"
            class="icon-btn"
            :aria-label="t('servers.support')"
            :title="t('servers.support')"
            @click="openUrl(group.subscription.supportUrl)"
          >
            <AppIcon name="external" :size="16" />
          </button>
          <button
            class="icon-btn"
            :aria-label="t('servers.update')"
            :title="t('servers.update')"
            :disabled="updating.has(group.subscription.id)"
            @click="update(group.subscription)"
          >
            <AppIcon name="refresh" :size="16" :class="updating.has(group.subscription.id) ? 'animate-spin' : ''" />
          </button>
          <button
            class="icon-btn"
            :aria-label="t('servers.deleteSubscriptionShort')"
            :title="t('servers.deleteSubscriptionShort')"
            @click="askDeleteSubscription(group.subscription)"
          >
            <AppIcon name="trash" :size="16" />
          </button>
        </template>
      </div>
      <div v-show="open(group)" :id="`rows-${group.id}`">
        <template v-if="group.subscription">
        <div class="sub-meta">
          <span v-if="usage(group.subscription)">{{ usage(group.subscription) }}</span>
          <span v-if="usedShare(group.subscription) !== null" class="bar" aria-hidden="true">
            <i
              :class="usedShare(group.subscription)! > 0.9 ? 'bg-danger' : 'bg-accent'"
              :style="{ width: `${Math.max(3, usedShare(group.subscription)! * 100)}%` }"
            />
          </span>
          <span v-if="expiry(group.subscription)" :class="{ 'text-danger': expiry(group.subscription)!.expired }">
            {{ expiry(group.subscription)!.text }}
          </span>
          <span>{{ updated(group.subscription) }}</span>
          <span v-if="group.subscription.hwidActive">{{ t("servers.hwidActive") }}</span>
        </div>
        <p v-if="group.subscription.announce" class="selectable notice">{{ group.subscription.announce }}</p>
        <Transition name="pop">
          <p v-if="group.subscription.lastError" class="selectable notice error">
            <AppIcon name="alert" :size="14" class="mt-0.5 shrink-0" />{{ group.subscription.lastError }}
          </p>
        </Transition>
        </template>

      <TransitionGroup tag="ul" name="list" class="rows" role="radiogroup" :aria-label="group.name">
        <li v-for="server in group.servers" :id="`server-${server.id}`" :key="server.id" class="server" :class="{ sel: server.id === selectedId }" :title="server.name">
          <button
            role="radio"
            :aria-checked="server.id === selectedId"
            :data-autofocus="(standalone && server.id === selectedId) || undefined"
            class="row-main"
            @click="select(server)"
          >
            <span class="dot" aria-hidden="true" />
            <span class="body">
              <span class="row-title"><ServerTitle :name="nameOf(server)" /></span>
              <span class="row-sub">
                <span class="truncate">{{ subtitle(server) }}</span>
                <AppIcon v-if="server.warnings?.length" name="alert" :size="12" class="shrink-0 text-warn" />
              </span>
            </span>
            <span class="ping tabular-nums">
              <template v-if="server.delayMs !== null">
                <span :class="delayClass(server.delayMs)">
                  {{ server.delayMs < 0 ? t("servers.timeout") : `${server.delayMs} ${t("servers.ms")}` }}
                </span>
              </template>
              <span v-else-if="testing" class="animate-pulse text-muted">…</span>
            </span>
          </button>
          <div class="acts">
            <button
              v-if="store.settings?.advancedNodes"
              class="icon-btn"
              :aria-label="t('nodes.title')"
              :title="t('nodes.title')"
              @click="editingNode = server"
            >
              <AppIcon name="settings" :size="16" />
            </button>
            <button class="icon-btn" :aria-label="t('servers.share')" :title="t('servers.share')" @click="sharing = server">
              <AppIcon name="qr" :size="16" />
            </button>
            <button
              v-if="!server.subscriptionId"
              class="icon-btn"
              :aria-label="t('common.delete')"
              :title="t('common.delete')"
              @click="askDeleteServer(server)"
            >
              <AppIcon name="trash" :size="16" />
            </button>
          </div>
        </li>
        <li v-if="group.servers.length === 0" key="empty" class="text-muted">{{ t("servers.empty") }}</li>
      </TransitionGroup>
      </div>
    </section>

    <Transition name="sheet">
      <ImportDialog v-if="importing" :initial="importText" @close="closeImport" />
    </Transition>
    <Transition name="sheet">
      <NodeEditor v-if="editingNode" :server="editingNode" @close="editingNode = null" />
    </Transition>
    <Transition name="sheet">
      <ShareDialog v-if="sharing" :server="sharing" @close="sharing = null" />
    </Transition>
    <Transition name="sheet">
      <ModalSheet v-if="confirming" :title="t('common.delete')" @close="confirming = null">
        <p class="text-sm">{{ confirming.text }}</p>
        <div class="mt-4 flex gap-2">
          <button class="btn btn-quiet flex-1" @click="confirming = null">{{ t("common.cancel") }}</button>
          <button class="btn btn-danger flex-1" @click="confirm">{{ t("common.delete") }}</button>
        </div>
      </ModalSheet>
    </Transition>
  </section>
</template>

<style scoped>
.list {
  /* The text of rows scales with the root, a TV's too. */
  font-size: 0.9375rem;
  /* Scrolled to, the list starts under the top edge. */
  scroll-margin-top: 1rem;
  container-type: inline-size;
}
.list-head {
  flex-wrap: wrap;
}
.list-head .panel-title {
  /* Keeps its own width: the buttons wrap under it, not over it. */
  flex: 1 0 auto;
}
.add {
  color: var(--color-accent);
}

.toolbar {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
  padding: 0.25rem 0.5rem 0.5rem;
}
.search {
  display: flex;
  flex: 1 1 12rem;
  align-items: center;
  gap: 0.5rem;
  height: 2.75rem;
  padding: 0 0.75rem;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-xl);
  background: var(--color-surface);
  color: var(--color-muted);
}
.search:focus-within {
  border-color: var(--color-accent);
}
.search input {
  flex: 1;
  min-width: 0;
  border: 0;
  background: none;
  color: var(--color-ink);
  outline: none;
}
.search input::placeholder {
  color: var(--color-muted);
}
.search .clear {
  display: grid;
  place-items: center;
  width: 2.75rem;
  height: 2.75rem;
  margin-right: -0.75rem;
  border-radius: var(--radius-lg);
}
.search .clear:hover {
  color: var(--color-ink);
}
.sort {
  flex: none;
  height: 2.75rem;
  padding: 0 0.625rem;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-xl);
  background: var(--color-surface);
  color: var(--color-ink);
}

.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
  padding: 0 0.5rem 0.5rem;
}
.chip {
  min-height: 2.75rem;
  padding: 0 0.875rem;
  border-radius: 999px;
  color: var(--color-muted);
  font-size: 0.8125rem;
  font-weight: 500;
}
.chip:hover {
  color: var(--color-ink);
}
.chip.on {
  background: var(--color-accent-soft);
  color: var(--color-accent);
}

.best {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.125rem 0.625rem;
  margin: 0 0.625rem 0.5rem;
  font-size: 0.875rem;
}
.best .pick {
  min-height: 2.75rem;
  padding: 0 0.5rem;
  border-radius: var(--radius-md);
  color: var(--color-accent);
  font-weight: 600;
}
.best .pick:hover {
  text-decoration: underline;
}

.empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 0.5rem;
  margin: 0.5rem;
  padding: 2.5rem 1.5rem;
  text-align: center;
}

.now {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  width: calc(100% - 1rem);
  min-height: 3.25rem;
  margin: 0.25rem 0.5rem 0.5rem;
  padding: 0 0.625rem;
  border-radius: var(--radius-xl);
  background: var(--color-accent-soft);
  text-align: left;
}
.now .dot {
  border-color: var(--color-accent);
  background: var(--color-accent);
}
.now .body {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.now-label {
  color: var(--color-accent);
  font-size: 0.6875rem;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
}
.group {
  margin-bottom: 0.25rem;
}
/* Stays under the top edge while the group's servers scroll past. */
.group-head {
  position: sticky;
  top: 0;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 0.25rem;
  padding: 0 0.25rem;
  border-bottom: 1px solid var(--color-raised);
  background: var(--color-surface);
}
.group-head.shut {
  border-bottom-color: transparent;
}
.toggle {
  display: flex;
  flex: 1;
  align-items: center;
  gap: 0.5rem;
  min-width: 0;
  min-height: 2.75rem;
  padding: 0 0.375rem;
  border-radius: var(--radius-lg);
  text-align: left;
}
.toggle:hover {
  background: var(--color-raised);
}
.chev {
  flex: none;
  color: var(--color-muted);
  transition: transform 0.2s;
}
.chev.turned {
  transform: rotate(90deg);
}
.group-head .name {
  display: flex;
  min-width: 0;
  margin: 0;
  font-size: 0.8125rem;
  font-weight: 600;
}
.group-head .count {
  flex: none;
  padding: 0 0.375rem;
  border-radius: 999px;
  background: var(--color-raised);
  color: var(--color-muted);
  font-size: 0.6875rem;
  line-height: 1.25rem;
}
.best-ping {
  margin-left: auto;
  flex: none;
  font-size: 0.75rem;
  font-weight: 600;
}
.sub-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 1rem;
  padding: 0.5rem 0.625rem;
  color: var(--color-muted);
  font-size: 0.75rem;
}
.bar {
  width: 7.5rem;
  height: 4px;
  overflow: hidden;
  border-radius: 4px;
  background: var(--color-raised);
}
.bar i {
  display: block;
  height: 100%;
}
.notice {
  display: flex;
  gap: 0.375rem;
  margin: 0 0.5rem 0.5rem;
  padding: 0.625rem 0.875rem;
  border-radius: var(--radius-xl);
  background: var(--color-warn-soft);
  color: var(--color-warn);
  font-size: 0.8125rem;
}
.notice.error {
  background: var(--color-danger-soft);
  color: var(--color-danger);
}

.rows {
  margin: 0;
  padding: 0;
  list-style: none;
}
.server {
  display: flex;
  align-items: center;
  min-width: 0;
  min-height: 3.25rem;
  padding-right: 0.25rem;
  border-radius: var(--radius-xl);
  transition: background-color 0.15s;
}
.server:hover {
  background: var(--color-raised);
}
.server.sel {
  background: var(--color-accent-soft);
}
.row-main {
  display: flex;
  flex: 1;
  align-items: center;
  gap: 0.75rem;
  min-width: 0;
  min-height: 3.25rem;
  padding: 0.25rem 0.5rem 0.25rem 0.625rem;
  border-radius: var(--radius-xl);
  text-align: left;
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
  flex: 1;
  min-width: 0;
}
.row-title {
  display: block;
  font-size: 0.875rem;
  font-weight: 500;
}
.sel .row-title {
  font-weight: 600;
}
.row-sub {
  display: flex;
  align-items: center;
  gap: 0.25rem;
  color: var(--color-muted);
  font-size: 0.75rem;
}
.sel .row-sub {
  color: var(--color-ink);
}
.ping {
  flex: none;
  min-width: 3.375rem;
  font-size: 0.8125rem;
  font-weight: 600;
  text-align: right;
}
.acts {
  display: flex;
  flex: none;
}

.tv .list {
  padding: 0.9rem;
}
.tv .panel-title {
  font-size: 1rem;
}
.tv .server,
.tv .row-main {
  min-height: 3.4rem;
}
.tv .row-title {
  font-size: 1rem;
}
.tv .row-sub,
.tv .sub-meta,
.tv .group-head .name {
  font-size: 0.8rem;
}
.tv .ping {
  font-size: 0.9rem;
}
</style>
