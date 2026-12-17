import { afterEach, describe, expect, it } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const SUPER = 'mock:super-admin'
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = SUPER, path = '/admins', scenario?: string) {
  sessionStorage.clear()
  resetUnresolved()
  const m = await mountApp(path, { token, ...(scenario ? { scenario } : {}) })
  await vi_waitFor(() => has(m.wrapper, 'admins-table') || has(m.wrapper, 'admins-error') || has(m.wrapper, 'audit-forbidden'))
  return m
}
async function vi_waitFor(cond: () => boolean) {
  for (let i = 0; i < 50 && !cond(); i++) {
    await flushPromises()
    await new Promise((r) => setTimeout(r, 5))
  }
  await flushPromises()
}
async function fillCommon(w: W) {
  await w.get('[data-testid="field-ref"] input').setValue('INC-1')
  await w.get('[data-testid="field-reason"] textarea').setValue('新人入职')
}
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
const isDisabled = (w: W) => submit(w).attributes('disabled') !== undefined

async function createFlow(w: W, name = 'new.hire', roles = ['auditor'], sources = '10.1.0.0/24\n127.0.0.1') {
  await q(w, 'admin-create').trigger('click')
  await w.get('[data-testid="field-admin-name"] input').setValue(name)
  for (const r of roles) await q(w, `role-pick-${r}`).setValue(true)
  await w.get('[data-testid="field-admin-sources"] textarea').setValue(sources)
  await fillCommon(w)
  await w.get('[data-testid="danger-confirm-input"] input').setValue(name)
}

describe('管理员页', () => {
  it('说明浏览器管理员使用密码，停用会结束已有会话', async () => {
    const { wrapper: w } = await open()
    expect(w.text()).toContain('初始密码')
    await q(w, 'admin-disable-alice.ops').trigger('click')
    await flushPromises()
    expect(q(w, 'danger-dialog').text()).toContain('已有会话')
  })

  it('超管：列表有名称、角色、状态、创建时间、最近活动；含已停用；自己的行有说明且没有操作按钮', async () => {
    const { wrapper: w } = await open()
    const t = q(w, 'admins-table')
    for (const h of ['名称', '角色', '允许来源', '状态', '创建时间', '最近活动']) expect(t.text()).toContain(h)
    expect(t.text()).toContain('alice.ops')
    expect(t.text()).toContain('已停用')
    expect(q(w, 'admin-self-mock-super-admin').text()).toContain('不能停用自己')
    expect(has(w, 'admin-disable-mock-super-admin')).toBe(false)
    expect(has(w, 'admin-roles-mock-super-admin')).toBe(false)
    // 静态文件管理员只读
    expect(has(w, 'admin-disable-mock-account-admin')).toBe(false)
    expect(has(w, 'admin-disable-alice.ops')).toBe(true)
    expect(has(w, 'admin-enable-dave.old')).toBe(true)
    expect(has(w, 'iam-contract-note')).toBe(false)
    expect(t.text()).toContain('10.0.0.0/24')
  })

  it('创建管理员：服务端生成的令牌只在成功回执里显示一次；点「我已保存」后不在 DOM、也不在任何存储里；列表出现新行', async () => {
    const { wrapper: w } = await open()
    await createFlow(w)
    expect(isDisabled(w)).toBe(false)
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'iam-token'))
    const token = q(w, 'iam-token').text()
    expect(token).toMatch(/^adm_[0-9a-f]{64}$/)
    expect(q(w, 'danger-request').text()).not.toContain(token)
    expect(q(w, 'iam-ok').exists()).toBe(true)
    await q(w, 'iam-token-saved').trigger('click')
    await flushPromises()
    expect(document.body.innerHTML).not.toContain(token)
    expect(w.html()).not.toContain(token)
    expect(JSON.stringify({ ...localStorage })).not.toContain(token)
    expect(JSON.stringify({ ...sessionStorage })).not.toContain(token)
    await vi_waitFor(() => q(w, 'admins-table').text().includes('new.hire'))
    expect(q(w, 'admins-table').text()).toContain('new.hire')
  })

  it('不点「我已保存」、直接用关闭按钮关掉：令牌同样被抹掉', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'closer.one')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'iam-token'))
    const token = q(w, 'iam-token').text()
    await q(w, 'danger-close').trigger('click')
    await flushPromises()
    expect(document.body.innerHTML).not.toContain(token)
    expect(JSON.stringify({ ...sessionStorage })).not.toContain(token)
  })

  it('复制按钮：写入剪贴板；剪贴板不可用时给出提示', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'copy.me')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'iam-token'))
    const written: string[] = []
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (s: string) => void written.push(s) }, configurable: true })
    await q(w, 'iam-token-copy').trigger('click')
    await flushPromises()
    expect(written[0]).toBe(q(w, 'iam-token').text())
    expect(q(w, 'iam-token-copy-status').text()).toBe('已复制')
    expect(JSON.stringify({ ...localStorage, ...sessionStorage })).not.toContain(written[0] as string) // 复制不留痕
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: async () => Promise.reject(new Error('no')) }, configurable: true })
    await q(w, 'iam-token-copy').trigger('click')
    await flushPromises()
    expect(q(w, 'iam-token-copy-status').text()).toContain('复制失败')
  })

  it('互斥的角色组合：选中即提示，提交被阻止；去掉一个后恢复', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'mix.up', ['emergency-stopper', 'resumer'])
    expect(q(w, 'roles-conflict').text()).toContain('互斥')
    expect(q(w, 'roles-conflict').text()).toContain('trading.halt')
    expect(q(w, 'iam-check-roles_conflict').exists()).toBe(false) // 已由上面的专用提示覆盖，不重复
    expect(isDisabled(w)).toBe(true)
    await q(w, 'role-pick-resumer').setValue(false)
    expect(has(w, 'roles-conflict')).toBe(false)
    expect(isDisabled(w)).toBe(false)
  })

  it('来源白名单必填：空、/0、格式不对、超过 20 项都不能提交；改成合法后恢复，请求体里是列表', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'src.check', ['auditor'], '')
    expect(q(w, 'iam-check-sources_required').exists()).toBe(true)
    expect(isDisabled(w)).toBe(true)
    const ta = w.get('[data-testid="field-admin-sources"] textarea')
    for (const bad of ['10.0.0.0/0', '10.0.0.1/24', 'not-an-ip', Array.from({ length: 21 }, (_v, i) => `10.0.${i}.1`).join('\n')]) {
      await ta.setValue(bad)
      expect(q(w, 'iam-check-sources_invalid').exists(), bad).toBe(true)
      expect(isDisabled(w), bad).toBe(true)
    }
    await ta.setValue('10.2.0.0/16\n  ::1  \n\n')
    expect(q(w, 'sources-count').text()).toContain('2')
    expect(isDisabled(w)).toBe(false)
    expect(q(w, 'danger-request').text()).toContain('"allowed_sources"')
    expect(q(w, 'danger-request').text()).toContain('10.2.0.0/16')
  })

  it('名称格式不对、没选角色：不能提交', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'Bad Name', ['auditor'])
    expect(q(w, 'iam-check-name_invalid').exists()).toBe(true)
    expect(isDisabled(w)).toBe(true)
    await w.get('[data-testid="field-admin-name"] input').setValue('fine.name')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('fine.name')
    await q(w, 'role-pick-auditor').setValue(false)
    expect(isDisabled(w)).toBe(true)
  })

  it('改角色：整组替换；成功后列表更新', async () => {
    const { wrapper: w } = await open()
    await q(w, 'admin-roles-alice.ops').trigger('click')
    expect((q(w, 'role-pick-account-admin').element as HTMLInputElement).checked).toBe(true)
    await q(w, 'role-pick-account-admin').setValue(false)
    await q(w, 'role-pick-risk-reader').setValue(true)
    await fillCommon(w)
    await w.get('[data-testid="danger-confirm-input"] input').setValue('alice.ops')
    expect(q(w, 'danger-request').text()).toContain('PUT /api/pri/v1/admin/iam/admins/alice.ops')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'iam-ok'))
    await vi_waitFor(() => q(w, 'admins-table').text().includes('risk-reader') && !q(w, 'admins-table').text().includes('alice.opsaccount-admin'))
    const row = w.findAll('tr').find((r) => r.text().includes('alice.ops'))
    expect(row?.text()).toContain('risk-reader')
  })

  it('停用与启用：键入名称确认；状态变化', async () => {
    const { wrapper: w } = await open()
    await q(w, 'admin-disable-carol.fund').trigger('click')
    await fillCommon(w)
    expect(isDisabled(w)).toBe(true)
    await w.get('[data-testid="danger-confirm-input"] input').setValue('carol.fund')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'admin-enable-carol.fund'))
    expect(has(w, 'admin-enable-carol.fund')).toBe(true)
    await q(w, 'danger-close').trigger('click')
    await flushPromises()
    await q(w, 'admin-enable-carol.fund').trigger('click')
    await fillCommon(w)
    await w.get('[data-testid="danger-confirm-input"] input').setValue('carol.fund')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'admin-disable-carol.fund'))
    expect(has(w, 'admin-disable-carol.fund')).toBe(true)
  })

  it('改来源：表单带出原名单；改后请求体含 allowed_sources 与 roles，列表更新', async () => {
    const { wrapper: w } = await open()
    await q(w, 'admin-roles-alice.ops').trigger('click')
    const ta = w.get('[data-testid="field-admin-sources"] textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe('10.0.0.0/24\n127.0.0.1')
    await ta.setValue('172.16.0.0/12')
    await fillCommon(w)
    await w.get('[data-testid="danger-confirm-input"] input').setValue('alice.ops')
    expect(q(w, 'danger-request').text()).toContain('172.16.0.0/12')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'iam-ok'))
    await vi_waitFor(() => q(w, 'admins-table').text().includes('172.16.0.0/12'))
    expect(q(w, 'admins-table').text()).toContain('172.16.0.0/12')
  })

  it('后端规则拒绝（6014，如名字被占用）：显示 IAM 规则拒绝与该 reason 的说明，未创建', async () => {
    const { wrapper: w } = await open()
    await createFlow(w, 'alice.ops')
    await submit(w).trigger('click')
    await vi_waitFor(() => has(w, 'result-iam_rule'))
    expect(q(w, 'result-iam_rule').text()).toContain('6014')
    expect(q(w, 'iam-rule-reason').text()).toContain('这个名称已被占用')
    expect(has(w, 'iam-token')).toBe(false)
  })

  it('写失败场景：IAM 写的审计降级（9001）按「状态未知，同键重试」处理，不显示令牌', async () => {
    const m = await open(SUPER, '/admins', 'write-audit-degraded')
    await createFlow(m.wrapper, 'will.fail')
    await submit(m.wrapper).trigger('click')
    await vi_waitFor(() => has(m.wrapper, 'danger-result'))
    expect(has(m.wrapper, 'iam-token')).toBe(false)
    expect(q(m.wrapper, 'result-iam_state_unknown').text()).toContain('同一个 Idempotency-Key')
  })

  it('读失败（真实 http 实现、没有后端）：显示错误态，可重试', async () => {
    const { createHttpIamApi } = await import('../../api/iam.ts')
    const { wrapper: w } = await (async () => {
      sessionStorage.clear()
      const m = await mountApp('/admins', { token: SUPER, iam: createHttpIamApi() })
      await vi_waitFor(() => has(m.wrapper, 'admins-error'))
      return m
    })()
    expect(has(w, 'admins-error')).toBe(true)
    expect(has(w, 'admin-create')).toBe(true)
  })

  it('普通管理员进不了管理员页：进 forbidden，侧栏没有链接', async () => {
    const { router, wrapper: w } = await open('mock:account-admin', '/admins')
    expect(router.currentRoute.value.name).toBe('forbidden')
    expect(w.find('a[href="/admins"]').exists()).toBe(false)
    expect(w.find('a[href="/roles"]').exists()).toBe(false)
  })

  it('超管侧栏有「访问控制」下的管理员与角色链接', async () => {
    const { wrapper: w } = await open()
    expect(w.find('a[href="/admins"]').exists()).toBe(true)
    expect(w.find('a[href="/roles"]').exists()).toBe(true)
    expect(w.find('a[href="/audit"]').exists()).toBe(true)
  })

  it('只读档位（iam=read）：没有创建与行操作，显示只读提示', async () => {
    const { createMockApi } = await import('../../api/mock/index.ts')
    const base = createMockApi(() => SUPER)
    const api = { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => (f.id === 'iam' ? { ...f, tier: 'read' as const } : f)) }) }
    sessionStorage.clear()
    const m = await mountApp('/admins', { token: SUPER, api })
    await vi_waitFor(() => has(m.wrapper, 'admins-table'))
    expect(has(m.wrapper, 'admin-create')).toBe(false)
    expect(has(m.wrapper, 'admin-disable-alice.ops')).toBe(false)
    expect(has(m.wrapper, 'read-only-notice')).toBe(true)
  })
})
