<script lang="ts">
import type { TimelineFailure } from "../../projection"
import type { HistoryReadFailure } from "../../stores/chat"

export type ErrorReportTarget = { failure: TimelineFailure | HistoryReadFailure; description: string }
</script>

<script setup lang="ts">
import { shallowRef, watch } from "vue"
import ErrorReportDialog from "./ErrorReportDialog.vue"

const props = defineProps<{ sessionId: string; branchId?: string }>()
const selected = shallowRef<ErrorReportTarget>()

function open(target: ErrorReportTarget): void {
  selected.value = target
}

watch([() => props.sessionId, () => props.branchId], () => { selected.value = undefined }, { flush: "sync" })
defineExpose({ open })
</script>

<template>
  <ErrorReportDialog v-if="selected && branchId" :session-id="sessionId" :branch-id="branchId" :failure="selected.failure" :description="selected.description" @close="selected = undefined" />
</template>
