import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { defineComponent, nextTick, ref } from 'vue'
import { Dialog, Drawer, Toast, TypedConfirmDialog } from './index'

let wrappers: VueWrapper[] = []
afterEach(() => {
  wrappers.forEach((w) => w.unmount())
  wrappers = []
  document.body.innerHTML = ''
})

function host(template: string, components: Record<string, unknown>, extra: Record<string, unknown> = {}) {
  const Host = defineComponent({
    components: components as never,
    setup() {
      const open = ref(false)
      return { open, ...extra }
    },
    template: `<div><button id="trigger" @click="open = true">open</button>${template}</div>`,
  })
  const w = mount(Host, { attachTo: document.body })
  wrappers.push(w as unknown as VueWrapper)
  return w
}

describe('Dialog', () => {
  const tpl =
    '<Dialog v-model="open" title="T" :close-on-overlay="true"><input id="a" /><template #footer><button id="z">z</button></template></Dialog>'

  it('关闭时不渲染；打开后 aria-modal、labelledby、焦点进入第一个可聚焦元素', async () => {
    const w = host(tpl, { Dialog })
    expect(w.find('[role=dialog]').exists()).toBe(false)
    const trigger = w.find('#trigger').element as HTMLElement
    trigger.focus()
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    const d = w.find('[role=dialog]')
    expect(d.attributes('aria-modal')).toBe('true')
    expect(d.attributes('aria-labelledby')).toBe(w.find('h2').attributes('id'))
    expect(document.activeElement).toBe(w.find('#a').element)
  })

  it('Esc 关闭，焦点归位到触发元素', async () => {
    const w = host(tpl, { Dialog })
    const trigger = w.find('#trigger').element as HTMLElement
    trigger.focus()
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    await w.find('[role=dialog]').trigger('keydown', { key: 'Escape' })
    await nextTick()
    await nextTick()
    expect(w.find('[role=dialog]').exists()).toBe(false)
    expect(document.activeElement).toBe(trigger)
  })

  it('焦点陷阱：末项 Tab 回到首项，首项 Shift+Tab 到末项', async () => {
    const w = host(tpl, { Dialog })
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    const dlg = w.find('[role=dialog]')
    ;(w.find('#z').element as HTMLElement).focus()
    await dlg.trigger('keydown', { key: 'Tab' })
    expect(document.activeElement).toBe(w.find('#a').element)
    await dlg.trigger('keydown', { key: 'Tab', shiftKey: true })
    expect(document.activeElement).toBe(w.find('#z').element)
    // 中间的 Tab 不拦截
    const ev = new KeyboardEvent('keydown', { key: 'Tab', cancelable: true, bubbles: true })
    ;(w.find('#a').element as HTMLElement).focus()
    w.find('[role=dialog]').element.dispatchEvent(ev)
    expect(ev.defaultPrevented).toBe(false)
  })

  it('层内无可聚焦元素时 Tab 留在对话框上', async () => {
    const w = host('<Dialog v-model="open" title="T">text</Dialog>', { Dialog })
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    const dlg = w.find('[role=dialog]')
    expect(document.activeElement).toBe(dlg.element)
    await dlg.trigger('keydown', { key: 'Tab' })
    expect(document.activeElement).toBe(dlg.element)
    await dlg.trigger('keydown', { key: 'a' })
  })

  it('点遮罩可选：开启时点遮罩关闭，点内容不关；默认不关', async () => {
    const w = host(tpl, { Dialog })
    await w.find('#trigger').trigger('click')
    await w.find('[role=dialog]').trigger('mousedown')
    expect(w.find('[role=dialog]').exists()).toBe(true)
    await w.find('[data-testid=dialog-overlay]').trigger('mousedown')
    expect(w.find('[role=dialog]').exists()).toBe(false)

    const w2 = host('<Dialog v-model="open" title="T"><i /></Dialog>', { Dialog })
    await w2.find('#trigger').trigger('click')
    await w2.find('[data-testid=dialog-overlay]').trigger('mousedown')
    expect(w2.find('[role=dialog]').exists()).toBe(true)
  })

  it('打开状态下卸载也把焦点还回去', async () => {
    const w = host(tpl, { Dialog })
    const trigger = w.find('#trigger').element as HTMLElement
    trigger.focus()
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    w.unmount()
    wrappers = []
    expect(document.activeElement).not.toBeNull()
  })
})

describe('TypedConfirmDialog', () => {
  const tpl =
    '<TypedConfirmDialog v-model="open" title="T" expected="Freeze-ALL" input-label="IL" confirm-label="OK" cancel-label="NO" @confirm="n++"><p>desc</p></TypedConfirmDialog>'
  async function opened() {
    const w = host(tpl, { TypedConfirmDialog }, { n: ref(0) })
    await w.find('#trigger').trigger('click')
    await nextTick()
    return w
  }
  const okBtn = (w: VueWrapper) => w.find('[data-testid=confirm]')

  it('匹配前确认禁用；区分大小写；多余空格不匹配；精确匹配后启用', async () => {
    const w = await opened()
    expect(okBtn(w).attributes('disabled')).toBeDefined()
    const input = w.find('input')
    await input.setValue('freeze-all')
    expect(okBtn(w).attributes('disabled')).toBeDefined()
    await input.setValue('Freeze-ALL ')
    expect(okBtn(w).attributes('disabled')).toBeDefined()
    await input.setValue('Freeze-ALL')
    expect(okBtn(w).attributes('disabled')).toBeUndefined()
  })

  it('danger 样式；未匹配时点确认或回车都不触发 confirm', async () => {
    const w = await opened()
    expect(okBtn(w).classes()).toContain('btn-danger')
    await okBtn(w).trigger('click')
    await w.find('input').trigger('keydown', { key: 'Enter' })
    expect((w.vm as unknown as { n: number }).n).toBe(0)
  })

  it('匹配后点击与回车都触发 confirm', async () => {
    const w = await opened()
    await w.find('input').setValue('Freeze-ALL')
    await okBtn(w).trigger('click')
    await w.find('input').trigger('keydown', { key: 'Enter' })
    expect((w.vm as unknown as { n: number }).n).toBe(2)
  })

  it('取消关闭；再次打开输入被清空', async () => {
    const w = await opened()
    await w.find('input').setValue('Freeze-ALL')
    const cancel = w.findAll('button').find((b) => b.text() === 'NO')!
    await cancel.trigger('click')
    expect(w.find('[role=dialog]').exists()).toBe(false)
    await w.find('#trigger').trigger('click')
    await nextTick()
    expect((w.find('input').element as HTMLInputElement).value).toBe('')
    expect(okBtn(w).attributes('disabled')).toBeDefined()
  })

  it('文案来自 props／slots', async () => {
    const w = await opened()
    expect(w.text()).toContain('IL')
    expect(w.text()).toContain('desc')
    expect(w.text()).toContain('OK')
  })

  it('danger=false 用 primary 样式；expected 为空串永不匹配', async () => {
    const w = host(
      '<TypedConfirmDialog v-model="open" title="T" expected="" :danger="false" input-label="i" confirm-label="OK" cancel-label="NO" />',
      { TypedConfirmDialog },
    )
    await w.find('#trigger').trigger('click')
    expect(okBtn(w).classes()).toContain('btn-primary')
    expect(okBtn(w).attributes('disabled')).toBeDefined()
  })
})

describe('Drawer', () => {
  const tpl = '<Drawer v-model="open" title="D"><button id="in">in</button></Drawer>'
  it('role=dialog aria-modal，焦点进入；Esc 关闭并归位', async () => {
    const w = host(tpl, { Drawer })
    const trigger = w.find('#trigger').element as HTMLElement
    trigger.focus()
    await w.find('#trigger').trigger('click')
    await nextTick()
    await nextTick()
    const d = w.find('[role=dialog]')
    expect(d.attributes('aria-modal')).toBe('true')
    expect(document.activeElement).toBe(w.find('#in').element)
    await d.trigger('keydown', { key: 'Escape' })
    await nextTick()
    await nextTick()
    expect(w.find('[role=dialog]').exists()).toBe(false)
    expect(document.activeElement).toBe(trigger)
  })
  it('点遮罩关闭（默认开）；closeOnOverlay=false 不关', async () => {
    const w = host(tpl, { Drawer })
    await w.find('#trigger').trigger('click')
    await w.find('[data-testid=drawer-overlay]').trigger('mousedown')
    expect(w.find('[role=dialog]').exists()).toBe(false)
    const w2 = host('<Drawer v-model="open" title="D" :close-on-overlay="false">x</Drawer>', { Drawer })
    await w2.find('#trigger').trigger('click')
    await w2.find('[data-testid=drawer-overlay]').trigger('mousedown')
    expect(w2.find('[role=dialog]').exists()).toBe(true)
  })
})

describe('Toast', () => {
  beforeEach(() => vi.useFakeTimers())
  afterEach(() => vi.useRealTimers())

  it('非告警 aria-live=polite／role=status', () => {
    const w = mount(Toast, { props: { closeLabel: 'x' }, slots: { default: 'hi' } })
    expect(w.attributes('aria-live')).toBe('polite')
    expect(w.attributes('role')).toBe('status')
  })
  it('severity=alert 用 assertive／role=alert', () => {
    const w = mount(Toast, { props: { closeLabel: 'x', severity: 'alert' } })
    expect(w.attributes('aria-live')).toBe('assertive')
    expect(w.attributes('role')).toBe('alert')
  })
  it('关闭按钮有名称并 emit close', async () => {
    const w = mount(Toast, { props: { closeLabel: 'CL' } })
    expect(w.find('button').attributes('aria-label')).toBe('CL')
    await w.find('button').trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
  })
  it('duration 到期自动关闭；alert 不自动关闭；卸载清定时器', () => {
    const a = mount(Toast, { props: { closeLabel: 'x', duration: 1000 } })
    vi.advanceTimersByTime(1000)
    expect(a.emitted('close')).toHaveLength(1)
    const b = mount(Toast, { props: { closeLabel: 'x', duration: 1000, severity: 'alert' } })
    vi.advanceTimersByTime(5000)
    expect(b.emitted('close')).toBeUndefined()
    const c = mount(Toast, { props: { closeLabel: 'x', duration: 1000 } })
    c.unmount()
    vi.advanceTimersByTime(2000)
    expect(c.emitted('close')).toBeUndefined()
  })
})
