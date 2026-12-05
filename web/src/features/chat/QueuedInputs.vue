<script setup lang="ts">
import { ref } from "vue"
import { useI18n } from "vue-i18n"
import type { QueuedInput } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useToastStore } from "../../stores/toast"

/**
 * The messages queued while the centred line runs, above the composer. Steer
 * sends the oldest one into the run at its next turn boundary; Remove drops
 * any of them. Both withdraw the message through `session.input.withdraw`.
 */
const props = defineProps<{ sessionId: string; branchId: string; items: readonly QueuedInput[] }>()
const { t } = useI18n()
const chat = useChatStore()
const toast = useToastStore()
const busy = ref(false)

async function withdraw(item: QueuedInput, steer: boolean): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    const original = chat.views[props.sessionId]?.methods.includes("session.sources")
      ? { steerSequence: item.sequence }
      : { steer: item.user }
    const result = await chat.withdrawInput(props.sessionId, props.branchId, item.id, steer ? original : undefined)
    if (result.status === "notHeld") toast.push({ tone: "info", title: t("queue.notHeld") })
  } catch (cause) {
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section class="queued-inputs" :aria-label="t('queue.title')">
    <h2 class="queued-title">{{ t("queue.title") }}</h2>
    <ol class="queued-list">
      <li v-for="(item, index) in items" :key="item.id" class="queued-item">
        <span class="queued-index">{{ index + 1 }}</span>
        <span class="queued-text">{{ item.text }}</span>
        <span v-for="skill in item.skills" :key="skill" class="queued-skill">{{ t("message.skillLoaded", { name: skill }) }}</span>
        <span v-for="hook in item.hooks ?? 0" :key="hook" class="queued-hook">{{ t("message.hookContext") }}</span>
        <UButton v-if="index === 0" color="neutral" variant="soft" size="sm" :disabled="busy" @click="withdraw(item, true)">{{ t("queue.steer") }}</UButton>
        <UButton color="neutral" variant="ghost" size="sm" :disabled="busy" @click="withdraw(item, false)">{{ t("queue.remove") }}</UButton>
      </li>
    </ol>
  </section>
</template>

<style scoped>
.queued-inputs { display: grid; gap: var(--space-1); padding: var(--space-2) var(--space-3); border: 1px dashed var(--border); border-radius: var(--radius-lg); background: var(--muted); font-size: var(--text-sm); }
.queued-title { margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.queued-list { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.queued-item { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.queued-index { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.queued-text { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.queued-skill, .queued-hook { color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
</style>
