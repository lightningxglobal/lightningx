import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { h } from 'vue'
import {
  Banner, Breadcrumb, Button, Card, EmptyState, IconButton, Skeleton, Stat, StatusPill, Tooltip,
  type PillStatus,
} from './index'

describe('Button', () => {
  it('渲染插槽并带 variant 类', () => {
    const w = mount(Button, { props: { variant: 'danger' }, slots: { default: 'X' } })
    expect(w.text()).toBe('X')
    expect(w.classes()).toContain('btn-danger')
    expect(w.attributes('type')).toBe('button')
  })
  it('loading 时禁用并 aria-busy，不触发点击', async () => {
    const w = mount(Button, { props: { loading: true }, slots: { default: 'X' } })
    expect(w.attributes('disabled')).toBeDefined()
    expect(w.attributes('aria-busy')).toBe('true')
    await w.trigger('click')
    expect(w.emitted('click')).toBeUndefined()
  })
  it('disabled 不触发点击；正常点击可触发', async () => {
    const d = mount(Button, { props: { disabled: true } })
    await d.trigger('click')
    expect(d.emitted('click')).toBeUndefined()
    const n = mount(Button)
    await n.trigger('click')
    expect(n.emitted('click')).toHaveLength(1)
    expect(n.attributes('aria-busy')).toBeUndefined()
  })
})

describe('IconButton', () => {
  it('aria-label 来自必填 label', () => {
    const w = mount(IconButton, { props: { label: 'close' }, slots: { default: 'x' } })
    expect(w.attributes('aria-label')).toBe('close')
  })
  it('disabled', () => {
    const w = mount(IconButton, { props: { label: 'a', disabled: true } })
    expect(w.attributes('disabled')).toBeDefined()
  })
})

describe('StatusPill', () => {
  const cases: [PillStatus, string][] = [
    ['healthy', '●'], ['unhealthy', '▲'], ['unreachable', '◌'],
    ['parse_error', '？'], ['stale', '⏱'], ['not_wired', '┄'], ['neutral', '○'],
  ]
  it.each(cases)('%s 固定图标 %s 加文字', (status, icon) => {
    const w = mount(StatusPill, { props: { status, label: 'L' } })
    expect(w.find('.icon').text()).toBe(icon)
    expect(w.find('.icon').attributes('aria-hidden')).toBe('true')
    expect(w.find('.text').text()).toBe('L')
    expect(w.attributes('data-status')).toBe(status)
  })
  it('未接入用虚线描边（样式类）', () => {
    const w = mount(StatusPill, { props: { status: 'not_wired', label: 'L' } })
    expect(w.classes()).toContain('pill-not_wired')
  })
})

describe('Card / Stat', () => {
  it('Card 标题、正文、页脚', () => {
    const w = mount(Card, { props: { title: 'T' }, slots: { default: 'B', footer: 'F' } })
    expect(w.find('h3').text()).toBe('T')
    expect(w.text()).toContain('B')
    expect(w.find('footer').text()).toBe('F')
  })
  it('Card 无标题无页脚不渲染头尾', () => {
    const w = mount(Card, { slots: { default: 'B' } })
    expect(w.find('header').exists()).toBe(false)
    expect(w.find('footer').exists()).toBe(false)
  })
  it('Stat 字符串原样显示（不转 number）', () => {
    const v = '12345678901234567890.123456789'
    const w = mount(Stat, { props: { label: 'L', value: v, change: '+0.10', trend: 'up' } })
    expect(w.find('.value').text()).toBe(v)
    expect(w.find('.change').text()).toContain('+0.10')
    expect(w.find('.arrow').text()).toBe('↑')
  })
  it('Stat 趋势箭头与无 change', () => {
    expect(mount(Stat, { props: { label: 'L', value: '1', change: 'c', trend: 'down' } }).find('.arrow').text()).toBe('↓')
    expect(mount(Stat, { props: { label: 'L', value: '1', change: 'c', trend: 'flat' } }).find('.arrow').text()).toBe('→')
    expect(mount(Stat, { props: { label: 'L', value: '1', change: 'c' } }).find('.arrow').exists()).toBe(false)
    expect(mount(Stat, { props: { label: 'L', value: '1' } }).find('.change').exists()).toBe(false)
  })
})

describe('Banner', () => {
  it('error 用 role=alert，info／warn 用 status', () => {
    expect(mount(Banner, { props: { variant: 'error' }, slots: { default: 'm' } }).attributes('role')).toBe('alert')
    expect(mount(Banner, { props: { variant: 'warn' } }).attributes('role')).toBe('status')
    expect(mount(Banner).attributes('role')).toBe('status')
  })
  it('图标对读屏隐藏，文字在插槽', () => {
    const w = mount(Banner, { props: { variant: 'warn' }, slots: { default: 'msg' } })
    expect(w.find('.icon').attributes('aria-hidden')).toBe('true')
    expect(w.text()).toContain('msg')
  })
})

describe('Skeleton', () => {
  it('行数与读屏标签', () => {
    const w = mount(Skeleton, { props: { lines: 3, label: 'loading' } })
    expect(w.findAll('.bar')).toHaveLength(3)
    expect(w.attributes('aria-busy')).toBe('true')
    expect(w.find('.sr').text()).toBe('loading')
    expect(w.findAll('.bar')[2]!.attributes('style')).toContain('60%')
  })
  it('默认一行、无标签', () => {
    const w = mount(Skeleton)
    expect(w.findAll('.bar')).toHaveLength(1)
    expect(w.find('.sr').exists()).toBe(false)
  })
})

describe('Tooltip', () => {
  it('悬停与聚焦显示，Esc／离开隐藏，role=tooltip 与 describedby 对应', async () => {
    const w = mount(Tooltip, {
      props: { text: 'tip' },
      attachTo: document.body,
      slots: { default: ({ describedby }: { describedby: string }) => h('button', { 'aria-describedby': describedby }, 'b') },
    })
    const tip = w.find('[role=tooltip]')
    expect(tip.isVisible()).toBe(false)
    expect(w.find('button').attributes('aria-describedby')).toBe(tip.attributes('id'))
    await w.trigger('mouseenter')
    expect(tip.isVisible()).toBe(true)
    await w.trigger('keydown', { key: 'Escape' })
    expect(tip.isVisible()).toBe(false)
    await w.find('button').trigger('focusin')
    expect(tip.isVisible()).toBe(true)
    await w.find('button').trigger('focusout')
    expect(tip.isVisible()).toBe(false)
    await w.trigger('mouseenter')
    await w.trigger('mouseleave')
    expect(tip.isVisible()).toBe(false)
    w.unmount()
  })
})

describe('Breadcrumb', () => {
  const items = [{ label: 'A', href: '#a' }, { label: 'B', href: '#b' }, { label: 'C' }]
  it('nav 有名称，末项 aria-current=page，前项是链接', async () => {
    const w = mount(Breadcrumb, { props: { items, label: 'path' } })
    expect(w.find('nav').attributes('aria-label')).toBe('path')
    expect(w.findAll('a')).toHaveLength(2)
    expect(w.find('[aria-current=page]').text()).toBe('C')
    await w.find('a').trigger('click')
    expect(w.emitted('navigate')![0]).toEqual([items[0]])
  })
  it('无 href 的非末项是纯文字', () => {
    const w = mount(Breadcrumb, { props: { items: [{ label: 'A' }, { label: 'B' }], label: 'p' } })
    expect(w.findAll('a')).toHaveLength(0)
  })
})

describe('EmptyState', () => {
  it('标题、描述、图标与操作插槽', () => {
    const w = mount(EmptyState, {
      props: { title: 'T', description: 'D' },
      slots: { icon: 'i', actions: '<button>go</button>' },
    })
    expect(w.text()).toContain('T')
    expect(w.text()).toContain('D')
    expect(w.find('.icon').attributes('aria-hidden')).toBe('true')
    expect(w.find('button').exists()).toBe(true)
  })
  it('只有标题', () => {
    const w = mount(EmptyState, { props: { title: 'T' } })
    expect(w.find('.desc').exists()).toBe(false)
    expect(w.find('.actions').exists()).toBe(false)
  })
})
