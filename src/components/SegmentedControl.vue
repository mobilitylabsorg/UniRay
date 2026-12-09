<script setup lang="ts" generic="T extends string">
defineProps<{ modelValue: T; options: { value: T; label: string }[]; label: string }>();
defineEmits<{ "update:modelValue": [value: T] }>();
</script>

<template>
  <div class="flex shrink-0 gap-0.5 rounded-lg bg-raised p-0.5" role="radiogroup" :aria-label="label">
    <button
      v-for="option in options"
      :key="option.value"
      role="radio"
      :aria-checked="modelValue === option.value"
      class="rounded-md px-2.5 py-1 text-xs font-medium transition-colors duration-200"
      :class="modelValue === option.value ? 'bg-accent text-accent-ink' : 'text-muted hover:text-ink'"
      @click="$emit('update:modelValue', option.value)"
    >
      {{ option.label }}
    </button>
  </div>
</template>
