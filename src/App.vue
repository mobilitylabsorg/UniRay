<script setup lang="ts">
import { nextTick, onMounted, watch } from "vue";
import { useI18n } from "vue-i18n";

import BottomNav from "./components/BottomNav.vue";
import CorpOtpPrompt from "./components/CorpOtpPrompt.vue";
import CorpTouchPrompt from "./components/CorpTouchPrompt.vue";
import ToastStack from "./components/ToastStack.vue";
import { events, toCmdError } from "./lib/api";
import { installBack } from "./lib/backStack";
import { installInputModality } from "./lib/inputModality";
import { checkHosts } from "./lib/secret";
import { focusFirst, installSpatialNav } from "./lib/spatialNav";
import { followSystemColors } from "./lib/theme";
import { installWindowFit } from "./lib/windowFit";
import { router } from "./router";
import { useAppStore } from "./stores/app";

const store = useAppStore();
const { t } = useI18n();
/** This webview is the macOS menu bar panel: the page alone, and the things
 * done once per app (links, auto-connect) are the main window's. */
const panel = location.hash.startsWith("#/panel");

installBack(router);
installInputModality();
// A computer's window is narrow on the connection screen and widens for the
// other pages. Not before the state is read: the platform is not known yet.
installWindowFit(router, () => store.snapshot !== null && store.isDesktop && !store.isTv);

// The hidden theme (lib/secret.ts).
watch(
  () => {
    const running = store.status === "disconnected" ? {} : (store.connection?.corps ?? {});
    return (store.snapshot?.corps ?? [])
      .filter((corp) => running[corp.id]?.state === "up")
      .flatMap((corp) => [corp.info?.host ?? "", corp.gateway]);
  },
  async (hosts) => {
    if ((await checkHosts(hosts)) && !panel) store.toast(t("settings.secretFound"));
  },
  { immediate: true },
);

// On a TV: the 10-foot layout (the `tv` class on <html>, see styles.css) and
// D-pad navigation, with the focus on each page's main control.
watch(
  () => store.isTv,
  (tv) => {
    document.documentElement.classList.toggle("tv", tv);
    if (tv) {
      installSpatialNav();
      void nextTick(() => focusPage());
    }
  },
  { immediate: true },
);

// A subscription offered by a uniray:// link is confirmed in the server
// list's import dialog (the servers tab, or the list on a wide window).
watch(
  () => store.pendingImport,
  (url) => {
    if (url) void router.push({ name: "servers" });
  },
);

function focusPage() {
  if (!store.isTv) return;
  const main = document.querySelector("main");
  if (main) focusFirst(main);
}

onMounted(async () => {
  // Desktop has no system palette; the call resolves to null there.
  followSystemColors();
  try {
    await store.init();
    if (panel) return;
    // uniray:// links: the one the app was started with, then each as it
    // arrives (src-tauri/src/deeplink.rs). A link that says what to do wins
    // over auto-connect.
    await events.deepLink(() => void store.takeDeepLinks());
    const linked = await store.takeDeepLinks();
    if (!linked && store.settings?.autoConnect && store.selectedServer && store.status === "disconnected") {
      void store.toggleConnection();
    }
  } catch (err) {
    store.toast(store.describe(toCmdError(err)), "error");
  }
});
</script>

<template>
  <RouterView v-if="panel && store.snapshot" />
  <!-- A phone or a narrow window: the tabs at the bottom. A wide window or a
       TV: the sidebar on the left, the page in the rest. -->
  <div v-else-if="!panel" class="flex h-full" :class="store.isTv ? '' : 'flex-col nav:flex-row'">
    <BottomNav v-if="store.isTv" variant="sidebar" />
    <div v-else class="flex shrink-0 max-nav:hidden"><BottomNav variant="sidebar" /></div>
    <!-- The status bar over a phone's page is transparent: what scrolls
         under it would show through its clock and icons. -->
    <div class="pointer-events-none fixed inset-x-0 top-0 z-40 h-[env(safe-area-inset-top)] bg-bg" aria-hidden="true" />
    <main class="min-h-0 flex-1 overflow-y-auto pt-[env(safe-area-inset-top)] [container-type:size]">
      <RouterView v-if="store.snapshot" v-slot="{ Component }">
        <Transition name="page" mode="out-in" @after-enter="focusPage">
          <component :is="Component" />
        </Transition>
      </RouterView>
    </main>
    <div v-if="!store.isTv" class="nav:hidden"><BottomNav /></div>
    <ToastStack />
    <CorpOtpPrompt />
    <CorpTouchPrompt />
  </div>
</template>
