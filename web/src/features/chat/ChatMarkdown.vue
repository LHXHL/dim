<script lang="ts">
import type { Component } from "vue"

// Module scope, not per instance: a per-row cache made every row render its plain
// text first and swap in the renderer a tick later, so each session switch kept
// re-measuring the timeline and held the restore cover open.
let renderer: Component | undefined
</script>

<script setup lang="ts">
import { copyText } from "../../clipboard"
import { loadMarkdownRenderer } from "./markdown-renderer"
import { onBeforeUnmount, onMounted, ref, shallowRef } from "vue"
import { useI18n } from "vue-i18n"
import { useToastStore } from "../../stores/toast"
import { markdownLinkPath } from "./markdown-links"
import { copyTextForClick } from "./markdown-copy"

defineProps<{
  content: string
  final: boolean
  messageId: string
}>()

const { t } = useI18n()
const toast = useToastStore()
/** markstream sizes code from a number, not CSS: 13px on 20px lines, the 14px type scale's code size. */
const codeBlockOptions = { fontSize: 13, lineHeight: 20 }
const MarkdownRender = shallowRef(renderer)
const isDark = ref(false)
let observer: MutationObserver | undefined

function readTheme(): void {
  isDark.value = document.documentElement.dataset.theme === "dark"
    || document.documentElement.classList.contains("dark")
}

onMounted(async () => {
  readTheme()
  observer = new MutationObserver(readTheme)
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme"] })
  renderer ??= await loadMarkdownRenderer()
  MarkdownRender.value = renderer
})

onBeforeUnmount(() => observer?.disconnect())

/**
 * A click copies: a workspace path, because it is not a page the browser can open,
 * or the inline code and LaTeX source markdown-copy recognises. Selecting text
 * ends with a click too, so a selection leaves both targets alone — a link whose
 * text is inline code reaches this handler with both, and the guard covers each.
 * Navigating away stays prevented either way.
 */
async function onMarkdownClick(event: MouseEvent): Promise<void> {
  const target = event.target
  if (!(target instanceof Element)) return
  const anchor = target.closest("a[href]")
  const path = anchor === null ? undefined : markdownLinkPath(anchor.getAttribute("href") ?? "")
  if (path !== undefined) event.preventDefault()
  if (window.getSelection()?.isCollapsed === false) return
  if (path !== undefined) {
    await copy(path, t("chat.pathCopied"))
    return
  }
  const text = copyTextForClick(target)
  if (text === undefined) return
  await copy(text, t("chat.copied"))
}

async function copy(text: string, title: string): Promise<void> {
  try {
    await copyText(text)
    toast.push({ tone: "success", title, description: text })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
</script>

<template>
  <component
    :is="MarkdownRender"
    v-if="MarkdownRender"
    class="chat-markdown"
    :class="{ dark: isDark }"
    :content="content"
    :final="final"
    :index-key="messageId"
    :is-dark="isDark"
    :code-block-options="codeBlockOptions"
    html-policy="escape"
    mode="chat"
    :node-virtual="false"
    @click="onMarkdownClick"
  />
  <div v-else class="chat-markdown chat-markdown--pending">{{ content }}</div>
</template>
