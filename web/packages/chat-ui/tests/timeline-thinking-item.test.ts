import { afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, reactive, type App, type VNode } from 'vue'
import { TimelineThinkingItem } from '../src'

const mounted: App[] = []

function mount(
  props: Record<string, unknown>,
  slots?: Record<string, () => VNode | string>,
): HTMLElement {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const app = createApp({
    render: () => h(TimelineThinkingItem, props as never, slots),
  })
  app.mount(host)
  mounted.push(app)
  return host
}

afterEach(() => {
  while (mounted.length > 0) mounted.pop()?.unmount()
  document.body.replaceChildren()
})

describe('TimelineThinkingItem', () => {
  it('renders the collapsed running title, excerpt, and separator', () => {
    const host = mount({
      blockId: 'thinking-1',
      content: 'full reasoning',
      isRunning: true,
      expanded: false,
      titleText: 'Thinking · 2s',
      excerpt: 'latest tail',
      excerptTruncated: false,
    }, {
      icon: () => h('span', { 'data-testid': 'thinking-icon' }),
      chevron: () => h('span', { 'data-testid': 'thinking-chevron' }),
    })

    const button = host.querySelector('button')
    expect(button?.getAttribute('aria-label')).toBe('Thinking · 2s')
    expect(button?.getAttribute('aria-expanded')).toBe('false')
    expect(host.querySelector('.thinking-title')?.textContent?.trim()).toBe('Thinking · 2s')
    expect(host.querySelector('[data-testid="timeline-thinking-separator"]')).not.toBeNull()
    expect(host.querySelector('[data-testid="timeline-thinking-excerpt-text"]')?.textContent)
      .toBe('latest tail')
    expect(host.querySelector('[data-testid="timeline-thinking-quote"]')).toBeNull()
    expect(host.querySelector('[data-testid="thinking-icon"]')).not.toBeNull()
    expect(host.querySelector('[data-testid="thinking-chevron"]')).not.toBeNull()
  })

  it('mounts the expanded quote and emits toggle from the native button', async () => {
    const toggle = vi.fn()
    const host = mount({
      blockId: 'thinking-2',
      content: 'full reasoning',
      isRunning: false,
      expanded: true,
      titleText: 'Thought for 2s',
      excerpt: 'ignored while expanded',
      excerptTruncated: false,
      onToggle: toggle,
    })

    expect(host.querySelector('[data-testid="timeline-thinking-quote"]')?.textContent)
      .toBe('full reasoning')
    expect(host.querySelector('[data-testid="timeline-thinking-excerpt"]')).toBeNull()
    host.querySelector('button')?.click()
    await Promise.resolve()
    expect(toggle).toHaveBeenCalledTimes(1)
  })

  it('renders expanded reasoning as markdown without markup characters', () => {
    const host = mount({
      blockId: 'thinking-md',
      content: 'think in **bold** words\n\n- first item\n\n```ts\nconst x = 1\n```\n\nsee [the guide](https://example.com)',
      isRunning: false,
      expanded: true,
      titleText: 'Thought for 2s',
      excerpt: 'ignored while expanded',
      excerptTruncated: false,
    })

    const quote = host.querySelector('[data-testid="timeline-thinking-quote"]')
    expect(quote?.querySelector('strong')?.textContent).toBe('bold')
    expect(quote?.querySelector('li')?.textContent).toContain('first item')
    expect(quote?.querySelector('pre, code')?.textContent).toContain('const x = 1')
    const link = quote?.querySelector('a')
    expect(link?.getAttribute('href')).toBe('https://example.com')
    expect(link?.textContent).toBe('the guide')
    const text = quote?.textContent ?? ''
    expect(text).not.toContain('**')
    expect(text).not.toContain('```')
  })

  it('escapes raw html inside expanded reasoning', () => {
    const host = mount({
      blockId: 'thinking-html',
      content: 'look at <b>not bold</b> here',
      isRunning: false,
      expanded: true,
      titleText: 'Thought for 2s',
      excerpt: 'ignored while expanded',
      excerptTruncated: false,
    })

    const quote = host.querySelector('[data-testid="timeline-thinking-quote"]')
    expect(quote?.querySelector('b')).toBeNull()
    expect(quote?.textContent).toContain('not bold')
  })

  it('keeps the collapsed excerpt as plain text', () => {
    const host = mount({
      blockId: 'thinking-collapsed',
      content: 'full **reasoning**',
      isRunning: true,
      expanded: false,
      titleText: 'Thinking',
      excerpt: 'tail with **markup** as typed',
      excerptTruncated: false,
    })

    const excerpt = host.querySelector('[data-testid="timeline-thinking-excerpt-text"]')
    expect(excerpt?.textContent).toBe('tail with **markup** as typed')
    expect(excerpt?.querySelector('strong')).toBeNull()
  })

  it('marks an excerpt whose source was longer than the rendered fragment', () => {
    const host = mount({
      blockId: 'thinking-3',
      content: 'full reasoning',
      isRunning: false,
      expanded: false,
      titleText: 'Thought for 2s',
      excerpt: 'tail',
      excerptTruncated: true,
    })

    expect(host.querySelector('[data-testid="timeline-thinking-excerpt"]')
      ?.classList.contains('has-source-gate')).toBe(true)
  })

  it('keeps collapsed reasoning controls out of keyboard navigation', async () => {
    const state = reactive({ expanded: true })
    const host = document.createElement('div')
    document.body.appendChild(host)
    const app = createApp({
      render: () => h(TimelineThinkingItem, {
        blockId: 'thinking-nav',
        content: 'see [the guide](https://example.com) for details',
        isRunning: false,
        expanded: state.expanded,
        titleText: 'Thought for 2s',
        excerpt: 'see the guide for details',
        excerptTruncated: false,
        onToggle: () => { state.expanded = !state.expanded },
      } as never),
    })
    app.mount(host)
    mounted.push(app)

    // Expanded: the rendered markdown link is keyboard reachable (no inert
    // ancestor stands between it and the block).
    await Promise.resolve()
    const quote = host.querySelector('[data-testid="timeline-thinking-quote"]')
    const link = quote?.querySelector('a')
    expect(link?.getAttribute('href')).toBe('https://example.com')
    expect(link?.closest('[inert]')).toBeNull()

    // Collapse through the toggle: the quote stays mounted (the collapse
    // animates over real content) but its controls leave the keyboard order.
    host.querySelector('button')?.click()
    await Promise.resolve()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(state.expanded).toBe(false)
    const collapsedLink = host.querySelector('[data-testid="timeline-thinking-quote"] a')
    expect(collapsedLink).not.toBeNull()
    expect(collapsedLink?.closest('[inert]')).not.toBeNull()

    // The excerpt and the toggle itself stay available.
    const button = host.querySelector('button')
    expect(button?.closest('[inert]')).toBeNull()
    expect(button?.getAttribute('aria-expanded')).toBe('false')
    expect(host.querySelector('[data-testid="timeline-thinking-excerpt-text"]')?.textContent)
      .toBe('see the guide for details')

    // Expanding again restores keyboard access to the same link.
    button?.click()
    await Promise.resolve()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(state.expanded).toBe(true)
    expect(host.querySelector('[data-testid="timeline-thinking-quote"] a')?.closest('[inert]'))
      .toBeNull()
  })
})
