<script setup lang="ts">
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import type { Mode } from "../lib/api";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import ConnectionCheck from "./ConnectionCheck.vue";
import SegmentedControl from "./SegmentedControl.vue";
import ServiceCheckModal from "./ServiceCheckModal.vue";
import SpeedTestModal from "./SpeedTestModal.vue";
import TrafficChart from "./TrafficChart.vue";

/** What else the connection has: the traffic of the last minute, the check,
 * the mode and the two tools. Under the power card and the routes. `only`
 * splits it where a layout puts the check elsewhere (a phone: right under
 * the routes). */
const props = defineProps<{ only?: "check" | "rest" }>();
const store = useAppStore();
const { t } = useI18n();

const showServiceCheck = ref(false);
const showSpeedTest = ref(false);

const busy = computed(() => store.status === "connecting" || store.status === "disconnecting");
const connected = computed(() => store.status === "connected");
const mode = computed(() => store.tunSupported && store.settings !== null);
const MODES = computed<{ value: Mode; label: string }[]>(() => [
  { value: "proxy", label: t("home.modeProxyShort") },
  { value: "tun", label: t("home.modeTun") },
]);
</script>

<template>
  <div v-if="props.only !== 'check' || connected" class="extras">
    <section v-if="connected && props.only !== 'check'" class="card block"><TrafficChart /></section>
    <section v-if="connected && props.only !== 'rest'" class="card block lines"><ConnectionCheck /></section>

    <template v-if="props.only !== 'check'">
      <section v-if="mode && store.settings" class="card block lines">
        <div class="sline mode-line">
          <div class="sline-body">
            <div class="sline-title">{{ t("home.mode") }}</div>
            <div class="sline-text">
              <template v-if="store.settings.mode === 'tun'">{{ t("home.tunAdminHint") }}</template>
              <template v-else>
                <span class="selectable tabular-nums">127.0.0.1:{{ store.settings.mixedPort }}</span>
                <template v-if="store.settings.proxyAuth"> · {{ t("settings.proxyAuth").toLowerCase() }}</template>
              </template>
            </div>
          </div>
          <fieldset :disabled="busy" class="contents">
            <SegmentedControl
              :model-value="store.settings.mode"
              :options="MODES"
              :label="t('home.mode')"
              @update:model-value="(value: Mode) => store.saveSettings({ mode: value })"
            />
          </fieldset>
        </div>
      </section>

      <div class="tools">
        <button type="button" class="btn-outline" @click="showServiceCheck = true">
          <AppIcon name="check" :size="16" />{{ t("tools.serviceCheck") }}
        </button>
        <button type="button" class="btn-outline" @click="showSpeedTest = true">
          <AppIcon name="gauge" :size="16" />{{ t("tools.speedTest") }}
        </button>
      </div>
    </template>

    <Transition name="sheet">
      <ServiceCheckModal v-if="showServiceCheck" @close="showServiceCheck = false" />
    </Transition>
    <Transition name="sheet">
      <SpeedTestModal v-if="showSpeedTest" @close="showSpeedTest = false" />
    </Transition>
  </div>
</template>

<style scoped>
.extras {
  display: flex;
  flex-direction: column;
  gap: 1rem;
}
.block {
  padding: 1rem 1.125rem;
}
.lines {
  --sline-height: 2.75rem;
}
.mode-line {
  flex-wrap: wrap;
}
/* The label and the address keep a readable width; the switch wraps under
   them in a narrow column instead of squeezing them to an ellipsis. */
.mode-line .sline-body {
  flex: 1 1 8rem;
}
.mode-line .sline-text {
  white-space: normal;
  overflow-wrap: anywhere;
}
.tools {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}
.tools .btn-outline {
  flex: 1;
}
.sline-title,
.sline-text {
  min-width: 0;
}
.tv .sline-title {
  font-size: 0.95rem;
}
.tv .sline-text {
  font-size: 0.8rem;
}
</style>
