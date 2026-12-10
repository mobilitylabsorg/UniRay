<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

// The app's own icon, the one the window and the launcher show.
import logo from "../../src-tauri/icons/64x64.png";
import { useAppStore } from "../stores/app";
import AppIcon, { type IconName } from "./AppIcon.vue";

/**
 * bar: the tab bar at the bottom of a phone or a narrow window.
 * sidebar: the column on the left of a wide window and of a TV (larger
 * there, see styles.css), with the Kill Switch's state at the bottom.
 */
const props = withDefaults(defineProps<{ variant?: "bar" | "sidebar" }>(), { variant: "bar" });
const { t } = useI18n();
const store = useAppStore();

const TABS: { to: string; icon: IconName; label: string; tvOnly?: boolean; desktopOnly?: boolean }[] = [
  { to: "/", icon: "power", label: "nav.home" },
  { to: "/routing", icon: "route", label: "nav.routing" },
  // A computer (its own traffic and that of the devices it is a gateway for).
  { to: "/connections", icon: "activity", label: "nav.connections", desktopOnly: true },
  // Elsewhere the list is on the connection screen.
  { to: "/servers", icon: "server", label: "nav.servers", tvOnly: true },
  { to: "/logs", icon: "logs", label: "nav.logs" },
  { to: "/settings", icon: "settings", label: "nav.settings" },
];
const tabs = computed(() =>
  TABS.filter((tab) => (!tab.tvOnly || (props.variant === "sidebar" && store.isTv)) && (!tab.desktopOnly || (store.isDesktop && !store.isTv))),
);
// Only where there is one: macOS and Windows. Armed counts as on: after a
// reboot the block is up before the setting is read.
const killSwitch = computed(() => {
  const platform = store.snapshot?.platform;
  if ((platform !== "macos" && platform !== "windows") || !store.settings) return null;
  return store.settings.killSwitch || Boolean(store.snapshot?.killSwitchArmed);
});
</script>

<template>
  <nav :data-nav-rail="variant === 'sidebar' || undefined" :aria-label="t('nav.label')" class="nav" :class="variant">
    <div v-if="variant === 'sidebar'" class="brand">
      <img :src="logo" alt="" draggable="false" />
      <span>UniRay</span>
    </div>
    <RouterLink v-for="tab in tabs" :key="tab.to" :to="tab.to" class="tab" exact-active-class="is-active" :active-class="tab.to === '/' ? '' : 'is-active'">
      <span class="icon">
        <AppIcon :name="tab.icon" :size="variant === 'bar' ? 20 : 19" />
        <!-- The connection tab says whether the VPN is on from every page, the
             settings tab that a new version is out. -->
        <span v-if="(tab.to === '/' && store.status === 'connected') || (tab.to === '/settings' && store.update)" class="dot" aria-hidden="true" />
      </span>
      {{ t(tab.label) }}
    </RouterLink>

    <template v-if="variant === 'sidebar'">
      <div class="grow" />
      <RouterLink v-if="killSwitch !== null" to="/settings" class="ks" :class="{ on: killSwitch }">
        <span class="ks-title"><span class="ks-dot" aria-hidden="true" />{{ killSwitch ? t("nav.killOn") : t("nav.killOff") }}</span>
        <span class="ks-hint">{{ killSwitch ? t("nav.killOnHint") : t("nav.killOffHint") }}</span>
      </RouterLink>
    </template>
  </nav>
</template>

<style scoped>
.nav {
  display: flex;
  flex: none;
  background: var(--color-surface);
}
.tab {
  display: flex;
  color: var(--color-muted);
  text-decoration: none;
  transition:
    color 0.2s,
    background-color 0.2s;
}
.icon {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
}
.dot {
  position: absolute;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--color-accent);
}

/* --- bar: the phone's tabs, 68px high, the active one with a pill behind its icon. */
.bar {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  min-height: 4.25rem;
  padding: 0 0.375rem env(safe-area-inset-bottom);
  border-top: 1px solid var(--color-line);
}
.bar .tab {
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 0.25rem;
  min-height: 2.75rem;
  font-size: 0.6875rem;
  font-weight: 500;
}
.bar .icon {
  width: 3.25rem;
  height: 1.75rem;
  border-radius: 999px;
  transition: background-color 0.2s;
}
.bar .dot {
  top: 0.125rem;
  right: 0.75rem;
}
.bar .tab.is-active {
  color: var(--color-accent);
  font-weight: 600;
}
.bar .tab.is-active .icon {
  background: var(--color-accent-soft);
}

/* --- sidebar: 212px, the TV's a little wider and its text larger. */
.sidebar {
  flex-direction: column;
  gap: 0.375rem;
  width: var(--nav-w, 13.25rem);
  padding: max(1.375rem, env(safe-area-inset-top)) 0.875rem 1.25rem;
  border-right: 1px solid var(--color-line);
}
.brand {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  padding: 0 0.625rem 1.125rem;
  font-size: 1.1875rem;
  font-weight: 700;
}
.brand img {
  width: 1.75rem;
  height: 1.75rem;
}
.sidebar .tab {
  align-items: center;
  gap: 0.6875rem;
  min-height: 2.75rem;
  padding: 0 0.75rem;
  border-radius: var(--radius-xl);
  font-size: 0.875rem;
  font-weight: 500;
}
.sidebar .tab:hover {
  background: var(--color-raised);
  color: var(--color-ink);
}
.sidebar .tab.is-active {
  background: var(--color-accent-soft);
  color: var(--color-accent);
  font-weight: 600;
}
.sidebar .dot {
  top: -0.25rem;
  right: -0.25rem;
  box-shadow: 0 0 0 2px var(--color-surface);
}
.grow {
  flex: 1;
}
.ks {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  padding: 0.75rem;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-xl);
  color: var(--color-muted);
  font-size: 0.75rem;
  line-height: 1.4;
  text-decoration: none;
}
.ks:hover {
  background: var(--color-raised);
}
.ks-title {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  color: var(--color-ink);
  font-size: 0.8125rem;
  font-weight: 600;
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

.tv .sidebar {
  --nav-w: 11.8rem;
  gap: 0.4rem;
  padding: 1.8rem 0.9rem;
}
.tv .brand {
  font-size: 1.2rem;
}
.tv .sidebar .tab {
  min-height: 2.8rem;
  gap: 0.7rem;
  font-size: 0.95rem;
}
.tv .ks {
  font-size: 0.8rem;
}
.tv .ks-title {
  font-size: 0.85rem;
}
</style>
