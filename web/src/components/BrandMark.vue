<script setup lang="ts">
import { dimMarkPath } from "./brand-mark"

// Official DimAgent mark (45:32), the same shape as the favicon and the desktop icon.
// Colored via currentColor. `animated`: the mark breathes, the startup loading
// indicator. index.html draws the same mark before the bundle loads; keep them in step.
withDefaults(defineProps<{ animated?: boolean }>(), { animated: false })
</script>

<template>
  <svg viewBox="0 0 45 32" aria-hidden="true" class="brand-mark" :class="{ 'is-animated': animated }">
    <path fill="currentColor" :d="dimMarkPath" />
  </svg>
</template>

<style scoped>
.brand-mark.is-animated { animation: brand-mark-breathe 1.6s ease-in-out infinite; }
@keyframes brand-mark-breathe {
  0% { opacity: .26; }
  50% { opacity: 1; }
  100% { opacity: .26; }
}
@media (prefers-reduced-motion: reduce) {
  .brand-mark.is-animated { opacity: 1; animation: none; }
}
</style>
