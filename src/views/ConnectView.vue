<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

import ClassicConnect from "../components/ClassicConnect.vue";
import ConnectionExtras from "../components/ConnectionExtras.vue";
import CorpList from "../components/CorpList.vue";
import PowerCard from "../components/PowerCard.vue";
import PresetCards from "../components/PresetCards.vue";
import RouteSummary from "../components/RouteSummary.vue";
import ServerList from "../components/ServerList.vue";
import ServerPreview from "../components/ServerPreview.vue";
import { hasCustomMascot } from "../lib/customMascot";
import { resolveMascot } from "../lib/mascot";
import { useAppStore } from "../stores/app";

/**
 * The connection screen. A computer has the classic one (ClassicConnect).
 * Elsewhere, a wide window: the power card and where the traffic
 * goes on the left, the servers and the work networks on the right. A phone
 * or a narrow window: one column with a short list of servers. A TV: the
 * power card beside a short list, the profiles under them.
 */
const store = useAppStore();
const { t } = useI18n();

const hasMascot = computed(() => resolveMascot(store.settings?.mascot, store.settings?.theme, hasCustomMascot.value) !== "none");
const phone = computed(() => !store.wide && !store.isTv);
/** A computer keeps the screen it has always had: the dial over the list. */
const classic = computed(() => store.isDesktop && !store.isTv);
const killSwitch = computed(() => (store.tunSupported && store.settings ? store.settings.killSwitch : null));
</script>

<template>
  <ClassicConnect v-if="classic" />
  <div v-else class="page connect" :class="{ wide: store.wide, phone, tv: store.isTv }">
    <header class="head">
      <div class="min-w-0">
        <h1 class="page-title">{{ t("nav.connection") }}</h1>
        <p v-if="store.wide" class="page-sub">{{ t("home.subtitle") }}</p>
      </div>
      <RouteSummary v-if="store.wide" variant="pill" />
      <!-- The sidebar has the Kill Switch's card; a phone and a TV have no sidebar. -->
      <RouterLink v-else-if="killSwitch !== null" to="/settings" class="ks" :class="{ on: killSwitch }">
        <span class="ks-dot" aria-hidden="true" />{{ killSwitch ? t("home.killShort") : t("nav.killOff") }}
      </RouterLink>
    </header>

    <!-- A wide window. -->
    <div v-if="store.wide" class="cols">
      <div class="col side">
        <PowerCard />
        <RouteSummary variant="card" />
        <ConnectionExtras />
      </div>
      <div class="col main-col">
        <ServerList />
        <CorpList />
      </div>
    </div>

    <!-- A TV. -->
    <div v-else-if="store.isTv" class="tv-grid" :class="{ roomy: hasMascot }">
      <PowerCard compact />
      <ServerPreview :limit="3" />
      <div class="presets">
        <PresetCards hide-custom />
      </div>
      <CorpList class="span" />
      <ConnectionExtras class="span" />
    </div>

    <!-- A phone or a narrow window. -->
    <div v-else class="col">
      <PowerCard compact />
      <RouteSummary variant="row" />
      <ConnectionExtras only="check" />
      <ServerPreview :limit="2" />
      <CorpList />
      <ConnectionExtras only="rest" />
    </div>
  </div>
</template>

<style scoped>
.head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 0.75rem;
  margin-bottom: 1.125rem;
}
.head .page-title {
  white-space: normal;
}
.col {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
}
.phone .page-title {
  font-size: 1.5rem;
}
.cols {
  display: grid;
  grid-template-columns: 19.5rem minmax(0, 1fr);
  gap: 1rem;
  align-items: start;
}
.cols .col {
  gap: 1rem;
}
.ks {
  display: inline-flex;
  align-items: center;
  gap: 0.4375rem;
  min-height: 2.75rem;
  border-radius: var(--radius-lg);
  color: var(--color-ink);
  font-size: 0.75rem;
  font-weight: 600;
  text-decoration: none;
}
.ks-dot {
  width: 0.5rem;
  height: 0.5rem;
  border-radius: 50%;
  background: var(--color-muted);
}
.ks.on .ks-dot {
  background: var(--color-accent);
}

.tv-grid {
  display: grid;
  grid-template-columns: 18rem minmax(0, 1fr);
  gap: 1.1rem;
  align-items: start;
}
.tv-grid.roomy {
  grid-template-columns: 23rem minmax(0, 1fr);
}
.tv-grid .presets,
.tv-grid .span {
  grid-column: 1 / -1;
}
.tv .page-title {
  font-size: 1.7rem;
}
.tv .ks {
  font-size: 0.9rem;
}
.tv .ks-dot {
  width: 0.5rem;
  height: 0.5rem;
}
</style>
