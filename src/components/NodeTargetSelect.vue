<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";

import { parseServerName, pickerLine } from "../lib/serverName";
import { targetCandidates } from "../lib/nodes";
import { useAppStore } from "../stores/app";

/** The server a `proxy` category goes through: the main one, or another plain Xray server. */
const props = defineProps<{ modelValue: string | null; label: string }>();
const emit = defineEmits<{ "update:modelValue": [value: string | null] }>();
const store = useAppStore();
const { t } = useI18n();

const candidates = computed(() => targetCandidates(store.servers));
/** The chosen server is gone: the main one is used, and the select says so. */
const missing = computed(() => !!props.modelValue && !candidates.value.some((server) => server.id === props.modelValue));
</script>

<template>
  <select
    class="field min-w-0 max-w-full px-2 text-xs"
    :value="modelValue ?? ''"
    :aria-label="label"
    @change="emit('update:modelValue', ($event.target as HTMLSelectElement).value || null)"
  >
    <option value="">{{ t("nodes.mainServer") }}</option>
    <option v-if="missing" :value="modelValue!" disabled>{{ t("nodes.targetMissing") }}</option>
    <option v-for="server in candidates" :key="server.id" :value="server.id">{{ pickerLine(parseServerName(server.name)) }}</option>
  </select>
</template>
