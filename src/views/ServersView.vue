<script setup lang="ts">
import ServerList from "../components/ServerList.vue";
</script>

<template>
  <!-- The whole list: a tab of its own on a TV, "all servers" from a phone. -->
  <div class="page">
    <ServerList standalone />
  </div>
</template>
