<script lang="ts">
// Report permits one draft per connection and Session. A late prepare must finish
// before a new dialog can replace it, even when the first dialog was unmounted.
const preparing = new Map<string, Promise<void>>()
</script>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { version as clientVersion } from "../../../../npm/package.json"
import { RpcError } from "../../rpc/client"
import { readAck, readGeneratedReport, readLocalReportPlan, readPreparedReport } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import type { TimelineFailure } from "../../projection"
import { useChatStore, type HistoryReadFailure } from "../../stores/chat"

const props = defineProps<{
  sessionId: string
  branchId: string
  failure: TimelineFailure | HistoryReadFailure
  description: string
}>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()
const connection = useConnectionStore()
const chat = useChatStore()
const { sessionId, branchId, failure } = props
const canRefresh = computed(() => connection.phase === "connected" && chat.views[sessionId]?.status === "ready")
const plan = shallowRef<ReturnType<typeof readLocalReportPlan>>()
const result = shallowRef<ReturnType<typeof readGeneratedReport>>()
const files = computed(() => result.value?.files ?? plan.value?.files)
const download = ref("")
const busy = ref(false)
const error = ref("")
let reportId: string | undefined
let closed = false

function discard(id: string): void {
  void connection.client.call("session.report.cancel", { sessionId, reportId: id, target: "report" }, readAck).catch(() => undefined)
}

function failed(cause: unknown): void {
  plan.value = undefined
  if (cause instanceof RpcError && cause.appError === "report_not_found") {
    reportId = undefined
    error.value = t("report.expired")
  } else error.value = cause instanceof Error ? cause.message : String(cause)
}

async function prepare(): Promise<void> {
  const previous = preparing.get(sessionId)
  const task = (async () => {
    if (previous) await previous
    if (closed) return
    const observed = {
      operation: "sequence" in failure ? failure.operation : "session_read",
      ...("code" in failure ? { code: failure.code } : {}),
      observedAt: new Date(failure.at).toISOString(), clientVersion,
    }
    const reference = "sequence" in failure ? { kind: "timeline", branchId, sequence: failure.sequence, observed } : { kind: "observed", observed }
    const draft = await connection.client.call("session.report.prepare", { sessionId, error: reference }, readPreparedReport)
    if (closed) { discard(draft.reportId); return }
    reportId = draft.reportId
    plan.value = draft.plan
  })()
  const settled = task.catch(() => undefined)
  preparing.set(sessionId, settled)
  try { await task } finally { if (preparing.get(sessionId) === settled) preparing.delete(sessionId) }
}

async function preview(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    if (reportId === undefined) await prepare()
    else plan.value = await connection.client.call("session.report.plan", {
      sessionId, reportId, generation: { kind: "local" }, redact: true,
    }, readLocalReportPlan)
  } catch (cause) { failed(cause) }
  finally { busy.value = false }
}

async function generate(): Promise<void> {
  if (busy.value || !plan.value || reportId === undefined) return
  busy.value = true
  try {
    const output = await connection.client.call("session.report.generate", { sessionId, reportId, planId: plan.value.planId }, readGeneratedReport)
    if (closed) return
    reportId = undefined
    plan.value = undefined
    download.value = URL.createObjectURL(output.zip)
    result.value = output
  } catch (cause) { failed(cause) }
  finally { busy.value = false }
}

watch(() => connection.phase, phase => {
  if (phase === "connected" || result.value) return
  reportId = undefined
  plan.value = undefined
  error.value = t("report.disconnected")
})
onMounted(preview)
onBeforeUnmount(() => {
  closed = true
  if (reportId !== undefined) discard(reportId)
  if (download.value) URL.revokeObjectURL(download.value)
})
</script>

<template>
  <UModal :open="true" :title="t('report.create')" @update:open="!$event && emit('close')">
    <template #body>
      <p class="mb-3 break-words">{{ description }}</p>
      <p v-if="error" role="alert">{{ error }}</p>
      <p v-else-if="busy" role="status">{{ t('common.loading') }}</p>
      <p v-if="result" class="whitespace-pre-wrap break-words">{{ result.body }}</p>
      <details v-for="(text, name) in files" :key="name" class="mt-2">
        <summary class="cursor-pointer font-mono">{{ name }}</summary>
        <pre class="mt-1 max-h-56 overflow-auto whitespace-pre-wrap break-words">{{ text }}</pre>
      </details>
    </template>
    <template #footer>
      <UButton color="neutral" variant="ghost" @click="emit('close')">{{ t('common.close') }}</UButton>
      <a v-if="result && download" :href="download" :download="result.filename" class="underline">{{ t('report.download') }}</a>
      <UButton v-else-if="error" :disabled="busy || !canRefresh" @click="preview">{{ t('report.refresh') }}</UButton>
      <UButton v-else :disabled="busy || !plan" @click="generate">{{ t('report.generate') }}</UButton>
    </template>
  </UModal>
</template>
