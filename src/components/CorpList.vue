<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

import CorpReconnectButton from "./CorpReconnectButton.vue";
import CorpSwitch from "./CorpSwitch.vue";
import { corpKindName } from "../lib/api";
import { useAppStore } from "../stores/app";

/** The work networks, one switch each: the card of the connection screen. The
 * networks are set up on the routing screen. */
const store = useAppStore();
const { t } = useI18n();

const corps = computed(() => {
  const running = store.status === "disconnected" ? {} : (store.connection?.corps ?? {});
  return (store.snapshot?.corps ?? []).map((corp) => {
    const status = running[corp.id] ?? null;
    const routes = corp.routes.length ? corp.routes : corp.learned.routes;
    const kind = corpKindName(corp.kind);
    const state = status ? t(`corp.state.${status.state}`) : t("corp.switchOff");
    return { id: corp.id, name: corp.name, status, text: [routes[0] ?? kind, state].join(" · ") };
  });
});
</script>

<template>
  <section v-if="store.snapshot?.corpAvailable" class="panel">
    <div class="panel-head">
      <div class="min-w-0">
        <h2 class="panel-title">{{ t("corp.work") }}</h2>
        <div class="hint">{{ t("corp.workHint") }}</div>
      </div>
      <RouterLink :to="{ name: 'routing', hash: '#corp' }" class="btn-outline shrink-0">{{ t("corp.addShort") }}</RouterLink>
    </div>
    <p v-if="corps.length === 0" class="empty">{{ t("corp.none") }}</p>
    <ul v-else>
      <li v-for="corp in corps" :key="corp.id" class="row-item">
        <RouterLink :to="{ name: 'routing', hash: '#corp' }" class="body">
          <span class="name">{{ corp.name }}</span>
          <span class="text">{{ corp.text }}</span>
        </RouterLink>
        <CorpReconnectButton :id="corp.id" :name="corp.name" :status="corp.status" />
        <CorpSwitch :id="corp.id" :name="corp.name" :status="corp.status" />
      </li>
    </ul>
  </section>
</template>

<style scoped>
.hint {
  color: var(--color-muted);
  font-size: 0.75rem;
}
.empty {
  margin: 0;
  padding: 0.5rem 0.625rem 0.75rem;
  color: var(--color-muted);
  font-size: 0.8125rem;
}
ul {
  margin: 0;
  padding: 0;
  list-style: none;
}
.row-item {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-height: 3.5rem;
  padding: 0 0.625rem;
}
.row-item + .row-item {
  border-top: 1px solid var(--color-raised);
}
.body {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
  padding: 0.25rem 0;
  border-radius: var(--radius-lg);
  color: inherit;
  text-decoration: none;
}
.name {
  font-size: 0.875rem;
  font-weight: 600;
}
.text {
  overflow: hidden;
  color: var(--color-muted);
  font-size: 0.75rem;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tv .hint,
.tv .text {
  font-size: 0.8rem;
}
.tv .name {
  font-size: 0.95rem;
}
</style>
