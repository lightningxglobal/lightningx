import { afterEach, describe, expect, it } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { resetUnresolved } from '../danger/unresolved.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { mountApp } from '../../test-utils.ts'
import RoleMatrix from './RoleMatrix.vue'

type W = VueWrapper
const SUPER = 'mock:super-admin'
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
async function until(cond: () => boolean) {
  for (let i = 0; i < 50 && !cond(); i++) {
    await flushPromises()
    await new Promise((r) => setTimeout(r, 5))
  }
  await flushPromises()
}

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
})

async function open(token = SUPER) {
  sessionStorage.clear()
  resetUnresolved()
  const m = await mountApp('/roles', { token })
  await until(() => has(m.wrapper, 'custom-roles-table') || has(m.wrapper, 'roles-error'))
  return m
}
const tier = (w: W, id: string, t: string) => q(w, `tier-${id}-${t}`)
const checked = (w: W, id: string, t: string) => tier(w, id, t).attributes('aria-checked') === 'true'

describe('角色页', () => {
  it('内置角色只读（没有操作列）；自定义角色 2 个（没有停用角色）', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'builtin-roles-table').text()).toContain('super-admin')
    expect(q(w, 'builtin-roles-table').text()).toContain('emergency-stopper')
    expect(q(w, 'builtin-roles-table').findAll('button')).toHaveLength(0)
    const t = q(w, 'custom-roles-table')
    for (const n of ['custom-desk-view', 'custom-stopper']) expect(t.text()).toContain(n)
    expect(t.text()).not.toContain('custom-legacy')
    expect(has(w, 'role-disable-custom-stopper')).toBe(false) // 不提供停用
  })

  it('矩阵：23 行（iam、mark.override、position.close、tier.pin、later.read 只能「不可看」），每格三态；可写自动包含可看；保存走危险操作骨架并出现在列表', async () => {
    const { wrapper: w } = await open()
    await q(w, 'role-create').trigger('click')
    expect(w.findAll('[data-testid^="matrix-row-"]')).toHaveLength(23)
    for (const id of ['iam', 'mark.override', 'position.close', 'tier.pin', 'later.read']) {
      expect(w.get(`[data-testid="tier-${id}-read"]`).attributes('disabled'), id).toBeDefined()
      expect(w.get(`[data-testid="tier-${id}-write"]`).attributes('disabled'), id).toBeDefined()
    }
    await w.get('[data-testid="field-role-name"] input').setValue('new.view')
    await tier(w, 'user.freeze', 'write').trigger('click')
    await tier(w, 'audit', 'read').trigger('click')
    expect(checked(w, 'user.freeze', 'write')).toBe(true)
    await w.get('[data-testid="field-ref"] input').setValue('CHG-1')
    await w.get('[data-testid="field-reason"] textarea').setValue('新岗位')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('new.view')
    expect(q(w, 'danger-request').text()).toContain('POST /api/pri/v1/admin/iam/roles')
    expect(q(w, 'danger-request').text()).toContain('user.freeze')
    await q(w, 'danger-submit').trigger('click')
    await until(() => has(w, 'iam-ok'))
    expect(q(w, 'iam-high-risk').exists()).toBe(true)
    await until(() => q(w, 'custom-roles-table').text().includes('new.view'))
    expect(q(w, 'custom-roles-table').text()).toContain('new.view')
  })

  it('互斥档位：矩阵里同时可写「暂停交易」与「恢复交易」，前端阻止提交并说明', async () => {
    const { wrapper: w } = await open()
    await q(w, 'role-create').trigger('click')
    await w.get('[data-testid="field-role-name"] input').setValue('both.ways')
    await tier(w, 'trade.stop', 'write').trigger('click')
    await tier(w, 'trade.resume', 'write').trigger('click')
    await w.get('[data-testid="field-ref"] input').setValue('CHG-2')
    await w.get('[data-testid="field-reason"] textarea').setValue('x')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('both.ways')
    expect(q(w, 'iam-check-features_conflict').text()).toContain('互斥')
    expect(q(w, 'danger-submit').attributes('disabled')).toBeDefined()
    await tier(w, 'trade.resume', 'read').trigger('click')
    expect(q(w, 'danger-submit').attributes('disabled')).toBeUndefined()
  })

  it('编辑已有自定义角色：预填档位', async () => {
    const { wrapper: w } = await open()
    await q(w, 'role-edit-custom-desk-view').trigger('click')
    expect(checked(w, 'risk.view', 'read')).toBe(true)
    expect(checked(w, 'user.freeze', 'read')).toBe(true)
    expect(q(w, 'field-role-name').find('input').attributes('disabled')).toBeDefined()
    await q(w, 'danger-close').trigger('click')
    await flushPromises()
  })

  it('普通管理员进不了角色页', async () => {
    const { router } = await open('mock:auditor')
    expect(router.currentRoute.value.name).toBe('forbidden')
  })
})

describe('角色矩阵控件：三态与键盘', () => {
  function mountMatrix(value: { id: string; tier: 'none' | 'read' | 'write' }[] = [], disabled = false) {
    const i18n = createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': zhCN, en } })
    const w = mount(RoleMatrix, { props: { modelValue: value, disabled }, global: { plugins: [i18n] }, attachTo: document.body })
    return w
  }
  const lastEmit = (w: VueWrapper) => (w.emitted('update:modelValue') ?? []).at(-1)?.[0]

  it('每行是 radiogroup，三个 radio；当前档位 aria-checked 且 tabindex=0，其余 -1', () => {
    const w = mountMatrix([{ id: 'trade.stop', tier: 'read' }])
    const row = w.get('[data-testid="matrix-row-trade.stop"]')
    expect(row.attributes('role')).toBe('radiogroup')
    expect(row.attributes('aria-label')).toContain('暂停交易')
    const radios = row.findAll('[role="radio"]')
    expect(radios.map((r) => r.attributes('aria-checked'))).toEqual(['false', 'true', 'false'])
    expect(radios.map((r) => r.attributes('tabindex'))).toEqual(['-1', '0', '-1'])
  })

  it('点击与方向键切换档位；Home／End 到头尾；到边界不越界', async () => {
    let value: { id: string; tier: 'none' | 'read' | 'write' }[] = []
    const w = mountMatrix(value)
    const radio = (t: string) => w.get(`[data-testid="tier-mark-${t}"]`)
    await radio('none').trigger('keydown', { key: 'ArrowRight' })
    expect(lastEmit(w)).toEqual([{ id: 'mark', tier: 'read' }])
    value = [{ id: 'mark', tier: 'read' }]
    await w.setProps({ modelValue: value })
    await radio('read').trigger('keydown', { key: 'ArrowDown' })
    expect(lastEmit(w)).toEqual([{ id: 'mark', tier: 'write' }])
    await radio('read').trigger('keydown', { key: 'End' })
    expect(lastEmit(w)).toEqual([{ id: 'mark', tier: 'write' }])
    await radio('read').trigger('keydown', { key: 'ArrowLeft' })
    expect(lastEmit(w)).toEqual([])
    await radio('read').trigger('keydown', { key: 'Home' })
    expect(lastEmit(w)).toEqual([])
    const n = (w.emitted('update:modelValue') ?? []).length
    await radio('read').trigger('keydown', { key: 'x' })
    expect((w.emitted('update:modelValue') ?? []).length).toBe(n)
    await radio('write').trigger('click')
    expect(lastEmit(w)).toEqual([{ id: 'mark', tier: 'write' }])
  })

  it('只读项没有「可写」、只写项没有「可看」、预留与仅编译角色可授项整行锁死', async () => {
    const w = mountMatrix()
    const dis = (id: string, t: string) => w.get(`[data-testid="tier-${id}-${t}"]`).attributes('disabled') !== undefined
    expect(dis('audit', 'write')).toBe(true)
    expect(dis('audit', 'read')).toBe(false)
    expect(dis('pending.cancel', 'read')).toBe(true)
    expect(dis('pending.cancel', 'write')).toBe(false)
    for (const id of ['later.read', 'mark.override']) {
      expect(dis(id, 'read')).toBe(true)
      expect(dis(id, 'write')).toBe(true)
    }
    expect(w.get('[data-testid="matrix-row-later.read"]').text()).toContain('不可授予')
    // 不允许的档位点了没反应
    await w.get('[data-testid="tier-audit-write"]').trigger('click')
    expect(w.emitted('update:modelValue')).toBeUndefined()
    await w.get('[data-testid="tier-audit-read"]').trigger('click')
    expect(lastEmit(w)).toEqual([{ id: 'audit', tier: 'read' }])
  })

  it('整体禁用时任何操作都不发事件；输出按目录顺序稳定', async () => {
    const off = mountMatrix([], true)
    await off.get('[data-testid="tier-mark-read"]').trigger('click')
    expect(off.emitted('update:modelValue')).toBeUndefined()
    const w = mountMatrix([{ id: 'mark', tier: 'read' }])
    await w.get('[data-testid="tier-trade.stop-write"]').trigger('click')
    expect((lastEmit(w) as { id: string }[]).map((x) => x.id)).toEqual(['trade.stop', 'mark'])
  })
})
