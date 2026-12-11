<script setup lang="ts">
// A connection waits for the one-time code of an OpenVPN network that has no
// TOTP key saved (src-tauri/src/corp.rs, `ask_otp`): asked here, answered
// with `corp_otp_answer`. Closing the sheet gives up connecting.
import { nextTick, onBeforeUnmount, onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";

import AppIcon from "./AppIcon.vue";
import ModalSheet from "./ModalSheet.vue";
import { api, events, toCmdError } from "../lib/api";
import { useAppStore } from "../stores/app";

const { t } = useI18n();
const store = useAppStore();

const request = ref<{ id: string; name: string } | null>(null);
const code = ref("");
const input = ref<HTMLInputElement | null>(null);

let unlisten: (() => void) | null = null;
onMounted(async () => {
  unlisten = await events.corpOtp(async (next) => {
    request.value = next;
    code.value = "";
    await nextTick();
    input.value?.focus();
  });
});
onBeforeUnmount(() => unlisten?.());

async function answer(value: string | null) {
  const asked = request.value;
  if (!asked) return;
  request.value = null;
  try {
    await api.corpOtpAnswer(asked.id, value);
  } catch (err) {
    // The connection stopped waiting (timed out, or was turned off): nothing to answer.
    const error = toCmdError(err);
    if (error.code !== "notFound") store.toast(store.describe(error), "error");
  }
}

function submit() {
  const typed = code.value.replace(/\s+/g, "");
  if (typed) void answer(typed);
}
</script>

<template>
  <Transition name="sheet">
    <ModalSheet v-if="request" :title="t('corp.otpAskTitle')" @close="answer(null)">
      <form class="space-y-4" @submit.prevent="submit">
        <p class="text-sm">{{ t("corp.otpAskText", { name: request.name }) }}</p>
        <input
          ref="input"
          v-model="code"
          class="field text-center font-mono text-lg tracking-widest"
          inputmode="numeric"
          autocomplete="one-time-code"
          autocapitalize="off"
          spellcheck="false"
          maxlength="64"
          :placeholder="t('corp.otpAskPlaceholder')"
          :aria-label="t('corp.otpAskPlaceholder')"
        />
        <div class="flex gap-2">
          <button type="button" class="btn flex-1 py-2.5 text-xs" @click="answer(null)">{{ t("common.cancel") }}</button>
          <button type="submit" class="btn btn-primary flex-1 py-2.5 text-xs" :disabled="!code.trim()">
            <AppIcon name="check" :size="16" />
            <span>{{ t("corp.otpAskSubmit") }}</span>
          </button>
        </div>
      </form>
    </ModalSheet>
  </Transition>
</template>
