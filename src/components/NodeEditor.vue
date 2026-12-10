<script setup lang="ts">
import { computed, ref } from "vue";
import { useI18n } from "vue-i18n";

import { api, type NodeEdit, type Server } from "../lib/api";
import { canChain, chainCandidates, chainOf } from "../lib/nodes";
import { parseServerName, pickerLine } from "../lib/serverName";
import { useAppStore } from "../stores/app";
import ModalSheet from "./ModalSheet.vue";

/** Advanced node settings: edit a server of your own, clone one from a
 * subscription, and set the server it is reached through (a proxy chain). */
const props = defineProps<{ server: Server }>();
const emit = defineEmits<{ close: [] }>();
const store = useAppStore();
const { t } = useI18n();

// The list may change under the sheet (a subscription update): read the live server.
const live = computed(() => store.servers.find((server) => server.id === props.server.id) ?? props.server);
const fromSubscription = computed(() => !!live.value.subscriptionId);
const plain = computed(() => canChain(live.value));
const name = ref(props.server.name);
const address = ref(props.server.address);
const port = ref(String(props.server.port));
const json = ref(props.server.source?.kind === "outbound" ? JSON.stringify(props.server.source.value, null, 2) : "");
const jsonError = ref("");

const label = (server: Server) => pickerLine(parseServerName(server.name));
const candidates = computed(() => chainCandidates(store.servers, live.value.id));
const chain = computed(() => chainOf(store.servers, live.value.id) ?? []);
const via = computed(() => chain.value.slice(0, -1));
const missingHop = computed(() => !!live.value.detour && !store.servers.some((server) => server.id === live.value.detour));

async function saveFields() {
  const edit: NodeEdit = { name: name.value };
  if (plain.value) {
    edit.address = address.value;
    edit.port = Number(port.value);
  }
  await store.run(() => api.updateServer(live.value.id, edit));
}

async function saveJson() {
  jsonError.value = "";
  let outbound: unknown;
  try {
    outbound = JSON.parse(json.value);
  } catch (err) {
    jsonError.value = String(err);
    return;
  }
  await store.run(() => api.updateServer(live.value.id, { name: name.value, outbound }));
}

async function clone() {
  const id = await store.run(() => api.cloneServer(live.value.id, t("nodes.cloneName", { name: live.value.name })));
  if (id) {
    store.toast(t("nodes.cloned"));
    emit("close");
  }
}

function setDetour(id: string) {
  return store.run(() => api.setServerDetour(live.value.id, id || null));
}
</script>

<template>
  <ModalSheet :title="t('nodes.title')" @close="emit('close')">
    <div class="flex flex-col gap-5">
      <p class="text-xs text-muted">{{ live.protocol }} · {{ live.address }}:{{ live.port }}</p>

      <section v-if="fromSubscription" class="flex flex-col gap-2">
        <p class="text-sm">{{ t("nodes.subscriptionHint") }}</p>
        <button class="btn btn-primary" @click="clone">{{ t("nodes.clone") }}</button>
      </section>

      <section v-else class="flex flex-col gap-2">
        <label class="text-sm font-medium" for="node-name">{{ t("nodes.name") }}</label>
        <input id="node-name" v-model="name" class="field selectable" spellcheck="false" />
        <template v-if="plain">
          <label class="text-sm font-medium" for="node-address">{{ t("nodes.address") }}</label>
          <input id="node-address" v-model="address" class="field selectable font-mono text-xs" spellcheck="false" autocapitalize="off" />
          <label class="text-sm font-medium" for="node-port">{{ t("nodes.port") }}</label>
          <input id="node-port" v-model="port" class="field selectable font-mono text-xs" inputmode="numeric" />
        </template>
        <p v-else class="text-xs text-muted">{{ t("nodes.nameOnly") }}</p>
        <button class="btn btn-primary" :disabled="!name.trim()" @click="saveFields">{{ t("common.save") }}</button>

        <details v-if="plain" class="mt-1">
          <summary class="cursor-pointer text-sm">{{ t("nodes.json") }}</summary>
          <p class="my-2 text-xs text-muted">{{ t("nodes.jsonHint") }}</p>
          <textarea v-model="json" class="field selectable h-48 w-full font-mono text-xs" spellcheck="false" :aria-label="t('nodes.json')" />
          <p v-if="jsonError" class="text-xs text-danger" role="alert">{{ jsonError }}</p>
          <button class="btn btn-quiet mt-2" @click="saveJson">{{ t("nodes.saveJson") }}</button>
        </details>
      </section>

      <section class="flex flex-col gap-2">
        <label class="text-sm font-medium" for="node-detour">{{ t("nodes.detour") }}</label>
        <p class="text-xs text-muted">{{ plain ? t("nodes.detourHint") : t("nodes.detourUnsupported") }}</p>
        <select
          id="node-detour"
          class="field px-2"
          :disabled="!plain"
          :value="live.detour && !missingHop ? live.detour : ''"
          @change="setDetour(($event.target as HTMLSelectElement).value)"
        >
          <option value="">{{ t("nodes.noDetour") }}</option>
          <option v-for="candidate in candidates" :key="candidate.id" :value="candidate.id">{{ label(candidate) }}</option>
        </select>
        <p v-if="missingHop" class="text-xs text-warn">{{ t("nodes.detourMissing") }}</p>
        <p v-else-if="via.length" class="text-xs text-muted">
          {{ t("nodes.path") }}: {{ [t("nodes.me"), ...via.map(label), label(live)].join(" → ") }}
        </p>
      </section>
    </div>
  </ModalSheet>
</template>
