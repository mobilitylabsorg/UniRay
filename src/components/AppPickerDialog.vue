<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";

import { api, type RunningApp } from "../lib/api";
import { visibleApps } from "../lib/apps";
import { useAppStore } from "../stores/app";
import AppIcon from "./AppIcon.vue";
import ModalSheet from "./ModalSheet.vue";
import ToggleSwitch from "./ToggleSwitch.vue";

/**
 * Pick apps among the running ones (as FlowZ does): each gets a rule by its
 * executable's name. `taken` are the apps that already have a rule.
 */
const props = defineProps<{ taken: string[] }>();
const emit = defineEmits<{ close: []; pick: [names: string[]] }>();
const store = useAppStore();
const { t } = useI18n();

const apps = ref<RunningApp[] | null>(null);
const query = ref("");
const showSystem = ref(false);
const taken = computed(() => new Set(props.taken.map((name) => name.toLowerCase())));
const selected = ref(new Set<string>());

async function load() {
  apps.value = null;
  apps.value = (await store.run(() => api.listProcesses())) ?? [];
}
onMounted(load);

const visible = computed(() => visibleApps(apps.value ?? [], query.value, showSystem.value, selected.value));

function toggle(name: string) {
  const next = new Set(selected.value);
  if (!next.delete(name)) next.add(name);
  selected.value = next;
}
</script>

<template>
  <ModalSheet :title="t('routing.appPickTitle')" @close="emit('close')">
    <div class="flex gap-2">
      <input v-model="query" class="field selectable min-w-0 flex-1" :placeholder="t('routing.appSearch')" spellcheck="false" autocapitalize="off" />
      <button class="icon-btn" :title="t('common.refresh')" :aria-label="t('common.refresh')" @click="load"><AppIcon name="refresh" :size="16" /></button>
    </div>
    <label class="mt-3 flex items-center gap-3 text-sm">
      <span class="flex-1">{{ t("routing.appSystem") }}</span>
      <ToggleSwitch v-model="showSystem" :label="t('routing.appSystem')" />
    </label>

    <p v-if="apps === null" class="py-8 text-center text-sm text-muted">…</p>
    <p v-else-if="visible.length === 0" class="py-8 text-center text-sm text-muted">{{ t("routing.appNone") }}</p>
    <ul v-else class="mt-3 divide-y divide-line">
      <li v-for="item in visible" :key="item.name">
        <button
          role="checkbox"
          :aria-checked="selected.has(item.name) || taken.has(item.name.toLowerCase())"
          :disabled="taken.has(item.name.toLowerCase())"
          class="flex w-full items-center gap-3 py-2.5 text-left disabled:opacity-50"
          @click="toggle(item.name)"
        >
          <span
            class="flex size-5 shrink-0 items-center justify-center rounded-md border-2"
            :class="selected.has(item.name) || taken.has(item.name.toLowerCase()) ? 'border-accent bg-accent text-accent-ink' : 'border-line'"
          >
            <AppIcon v-if="selected.has(item.name) || taken.has(item.name.toLowerCase())" name="check" :size="12" />
          </span>
          <span class="min-w-0 flex-1">
            <span class="block truncate text-sm font-medium">{{ item.name }}</span>
            <span v-if="item.path" class="block truncate font-mono text-[11px] text-muted" :title="item.path">{{ item.path }}</span>
          </span>
          <span v-if="item.count > 1" class="shrink-0 text-xs text-muted tabular-nums">×{{ item.count }}</span>
        </button>
      </li>
    </ul>

    <button class="btn btn-primary sticky bottom-0 mt-3 w-full" :disabled="selected.size === 0" @click="emit('pick', [...selected])">
      {{ t("routing.appAdd") }} · {{ selected.size }}
    </button>
  </ModalSheet>
</template>
