<script setup lang="ts" generic="T extends string">
/** A choice of a few, as in the routing screen: the chosen one is filled, in
 * the color of what it does (ink: direct, accent: VPN, danger: block). */
defineProps<{
  modelValue: T;
  options: { value: T; label: string; tone?: "ink" | "accent" | "danger" }[];
  label: string;
  /** Fills the width (a phone), the buttons sharing it. */
  block?: boolean;
  /** Smaller buttons: one of many in a list. */
  compact?: boolean;
}>();
defineEmits<{ "update:modelValue": [value: T] }>();
</script>

<template>
  <div class="seg" :class="{ block, compact }" role="group" :aria-label="label">
    <button
      v-for="option in options"
      :key="option.value"
      type="button"
      :aria-pressed="modelValue === option.value"
      :class="[modelValue === option.value ? `on-${option.tone ?? 'accent'}` : '']"
      @click="$emit('update:modelValue', option.value)"
    >
      {{ option.label }}
    </button>
  </div>
</template>

<style scoped>
.seg {
  display: flex;
  flex: none;
  gap: 0.25rem;
  padding: 0.25rem;
  border-radius: var(--radius-2xl);
  background: var(--color-raised);
}
.seg.block {
  width: 100%;
}
.seg button {
  min-width: 6.5rem;
  height: 2.75rem;
  padding: 0 0.5rem;
  border-radius: var(--radius-xl);
  color: var(--color-muted);
  font-size: 0.8125rem;
  font-weight: 600;
  transition:
    color 0.2s,
    background-color 0.2s;
}
.seg.compact {
  gap: 0.125rem;
  padding: 0.1875rem;
  border-radius: var(--radius-xl);
}
.seg.compact button {
  min-width: 4.5rem;
  height: 2rem;
  border-radius: var(--radius-lg);
  font-size: 0.75rem;
}
@media (pointer: coarse) {
  .seg.compact button {
    height: 2.5rem;
  }
}
.seg.block button {
  flex: 1;
  min-width: 0;
}
.seg button:hover:not(.on-ink, .on-accent, .on-danger) {
  color: var(--color-ink);
}
.seg button.on-ink {
  background: var(--color-ink);
  color: var(--color-bg);
}
.seg button.on-accent {
  background: var(--color-accent);
  color: var(--color-accent-ink);
}
.seg button.on-danger {
  background: var(--color-danger);
  color: var(--color-danger-ink);
}
</style>
