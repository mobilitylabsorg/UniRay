<script setup lang="ts">
import type { ServerName } from "../lib/serverName";
import ServerFlag from "./ServerFlag.vue";

/** A server's name with its flag and tag's emoji in front, cut with an ellipsis. */
defineProps<{ name: ServerName }>();
</script>

<template>
  <span class="flex min-w-0 items-center gap-1.5">
    <ServerFlag :name="name" class="shrink-0" />
    <span v-if="name.emoji" class="shrink-0 text-[0.95em] leading-none">{{ name.emoji }}</span>
    <span class="truncate">{{ name.title }}</span>
  </span>
</template>
