import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { defineComponent, h, nextTick, ref } from 'vue'
import { ErrorBoundary, Table, Tabs } from './index'

const columns = [
  { key: 'name', label: 'Name' },
  { key: 'qty', label: 'Qty', numeric: true },
]

describe('Table', () => {
  it('渲染表头与行；数字列右对齐类；th scope=col', () => {
    const w = mount(Table, {
      props: { columns, rows: [{ name: 'a', qty: '1.50' }], caption: 'cap', rowKey: 'name' },
    })
    expect(w.findAll('th')).toHaveLength(2)
    expect(w.find('th').attributes('scope')).toBe('col')
    expect(w.findAll('td')[1]!.classes()).toContain('num')
    expect(w.findAll('td')[1]!.text()).toBe('1.50')
    expect(w.find('caption').text()).toBe('cap')
  })
  it('td 带 data-label 供窄屏卡片列表使用', () => {
    const w = mount(Table, { props: { columns, rows: [{ name: 'a', qty: '1' }] } })
    expect(w.findAll('td')[0]!.attributes('data-label')).toBe('Name')
  })
  it('密度类', () => {
    expect(mount(Table, { props: { columns, rows: [], density: 'compact' } }).find('table').classes()).toContain('d-compact')
    expect(mount(Table, { props: { columns, rows: [] } }).find('table').classes()).toContain('d-default')
  })
  it('空态插槽', () => {
    const w = mount(Table, { props: { columns, rows: [] }, slots: { empty: 'nothing' } })
    expect(w.find('.empty-row').text()).toBe('nothing')
    expect(mount(Table, { props: { columns, rows: [{ name: 'a', qty: '1' }] } }).find('.empty-row').exists()).toBe(false)
  })
  it('单元格插槽', () => {
    const w = mount(Table, {
      props: { columns, rows: [{ name: 'a', qty: '1' }] },
      slots: { 'cell-name': ({ value }: { value: unknown }) => h('b', `<${String(value)}>`) },
    })
    expect(w.find('b').text()).toBe('<a>')
  })
})

describe('Tabs', () => {
  const items = [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }, { id: 'c', label: 'C' }]
  function setup(initial = 'a') {
    const Host = defineComponent({
      components: { Tabs },
      setup() {
        const v = ref(initial)
        return { v, items }
      },
      template: '<Tabs v-model="v" :items="items" label="t"><template #default="{ active }"><p class="p">{{ active }}</p></template></Tabs>',
    })
    return mount(Host, { attachTo: document.body })
  }
  it('aria：tablist／tab／tabpanel、selected、roving tabindex', () => {
    const w = setup()
    expect(w.find('[role=tablist]').attributes('aria-label')).toBe('t')
    const tabs = w.findAll('[role=tab]')
    expect(tabs.map((t) => t.attributes('aria-selected'))).toEqual(['true', 'false', 'false'])
    expect(tabs.map((t) => t.attributes('tabindex'))).toEqual(['0', '-1', '-1'])
    const panel = w.find('[role=tabpanel]')
    expect(panel.attributes('aria-labelledby')).toBe(tabs[0]!.attributes('id'))
    expect(tabs[0]!.attributes('aria-controls')).toBe(panel.attributes('id'))
    w.unmount()
  })
  it('左右键、Home、End 切换并移动焦点，首尾循环', async () => {
    const w = setup()
    const tabs = () => w.findAll('[role=tab]')
    await tabs()[0]!.trigger('keydown', { key: 'ArrowRight' })
    expect(w.find('.p').text()).toBe('b')
    expect(document.activeElement).toBe(tabs()[1]!.element)
    await tabs()[1]!.trigger('keydown', { key: 'End' })
    expect(w.find('.p').text()).toBe('c')
    await tabs()[2]!.trigger('keydown', { key: 'ArrowRight' })
    expect(w.find('.p').text()).toBe('a')
    await tabs()[0]!.trigger('keydown', { key: 'ArrowLeft' })
    expect(w.find('.p').text()).toBe('c')
    await tabs()[2]!.trigger('keydown', { key: 'Home' })
    expect(w.find('.p').text()).toBe('a')
    await tabs()[0]!.trigger('keydown', { key: 'x' })
    expect(w.find('.p').text()).toBe('a')
    w.unmount()
  })
  it('点击切换', async () => {
    const w = setup()
    await w.findAll('[role=tab]')[2]!.trigger('click')
    expect(w.find('.p').text()).toBe('c')
    w.unmount()
  })
})

describe('ErrorBoundary', () => {
  const Bad = defineComponent({
    setup() {
      throw new Error('boom')
    },
    render: () => h('i'),
  })
  it('无错误时渲染子树', () => {
    const w = mount(ErrorBoundary, { slots: { default: '<p class="ok">ok</p>' } })
    expect(w.find('.ok').exists()).toBe(true)
  })
  it('子树抛错只影响自身：显示 fallback，不向外抛，emit error', async () => {
    const w = mount(
      {
        components: { ErrorBoundary, Bad },
        template: '<div><span class="sib">sib</span><ErrorBoundary><Bad /><template #fallback="{ error }"><b class="fb">{{ error.message }}</b></template></ErrorBoundary></div>',
      },
    )
    await nextTick()
    expect(w.find('.sib').exists()).toBe(true)
    expect(w.find('.fb').text()).toBe('boom')
    expect(w.find('[role=alert]').exists()).toBe(true)
  })
  it('reset 后重新渲染子树', async () => {
    const flaky = ref(true)
    const Child = defineComponent({
      setup() {
        if (flaky.value) throw new Error('x')
        return () => h('p', { class: 'ok' }, 'ok')
      },
    })
    const w = mount({
      components: { ErrorBoundary, Child },
      template: '<ErrorBoundary><Child /><template #fallback="{ reset }"><button class="r" @click="reset">r</button></template></ErrorBoundary>',
    })
    await nextTick()
    flaky.value = false
    await w.find('.r').trigger('click')
    expect(w.find('.ok').exists()).toBe(true)
  })
})
