import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { ApiError, type AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved, UNRESOLVED_KEY } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const ADMIN = 'mock:account-admin'
const ADMIN_RISK = 'mock:account-admin,risk-reader'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

enableAutoUnmount(afterEach)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = ADMIN, scenario?: string, api?: AdminApi) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/accounts', { token, ...(api ? { api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'status-group-1') || has(m.wrapper, 'status-read-failed')).toBe(true))
  await flushPromises()
  return m
}
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)
async function fillCommon(w: W, o: { ref?: string; reason?: string } = {}) {
  await input(w, 'field-ref').setValue(o.ref ?? 'INC-88')
  await w.get('[data-testid="field-reason"] textarea').setValue(o.reason ?? '凭据被盗')
}
async function confirmWith(w: W, word: string) {
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}
const reqBody = (w: W) => w.get('[data-testid="danger-request"] pre').text()
const submitBtn = (w: W) => w.get('[data-testid="danger-submit"]')
const disabled = (w: W) => submitBtn(w).attributes('disabled') !== undefined

function withTiers(token: string, tiers: Record<string, 'none' | 'read' | 'write'>): AdminApi {
  const base = createMockApi(() => token)
  return { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: tiers[f.id] ?? f.tier })) }) }
}

async function runFreeze(scenario?: string, token = ADMIN, user = '4242') {
  const m = await open(token, scenario)
  await q(m.wrapper, 'open-freezeUser').trigger('click')
  await input(m.wrapper, 'field-user').setValue(user)
  await fillCommon(m.wrapper)
  await confirmWith(m.wrapper, user)
  await submitBtn(m.wrapper).trigger('click')
  await flushPromises()
  return m
}

describe('账户与用户页：按功能档位显隐入口', () => {
  it('account-admin：四个入口都在，没有只读提示；账户标志区块写明无权读取且不阻塞', async () => {
    const { wrapper: w } = await open()
    for (const id of ['freezeUser', 'unfreezeUser', 'setAccountStatus', 'setAccountDisposition']) expect(has(w, `open-${id}`), id).toBe(true)
    expect(has(w, 'read-only-notice')).toBe(false)
    expect(q(w, 'accounts-gap').text()).toContain('账户查询')
    await q(w, 'open-freezeUser').trigger('click')
    expect(q(w, 'flags-forbidden').text()).toContain('当前角色无权读取（需要 risk.read）')
    await input(w, 'field-user').setValue('4242')
    await fillCommon(w)
    await confirmWith(w, '4242')
    // 读不到账户标志不阻塞提交
    expect(disabled(w)).toBe(false)
  })

  it('两个功能项都只有 read 档：不渲染任何写入口，显示只读提示条；状态仍可看', async () => {
    const { wrapper: w } = await open(ADMIN, undefined, withTiers(ADMIN, { 'user.freeze': 'read', 'account.restrict': 'read' }))
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
    expect(q(w, 'read-only-notice').text()).toContain('只有只读权限')
    expect(has(w, 'status-group-1')).toBe(true)
  })

  it('只有 account.restrict 写档：冻结入口隐藏并说明；标志与处置入口在', async () => {
    const { wrapper: w } = await open(ADMIN, undefined, withTiers(ADMIN, { 'user.freeze': 'read' }))
    expect(has(w, 'open-freezeUser')).toBe(false)
    expect(has(w, 'open-unfreezeUser')).toBe(false)
    expect(has(w, 'open-setAccountStatus')).toBe(true)
    expect(has(w, 'noaccess-freeze')).toBe(true)
  })

  it('risk-reader（两个功能项都是 none）：进 forbidden，页面不渲染', async () => {
    const { router, wrapper: w } = await mountApp('/accounts', { token: 'mock:risk-reader' })
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('forbidden')
    expect(has(w, 'accounts-page')).toBe(false)
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
  })
})

describe('冻结用户', () => {
  it('输错用户号不能提交，输对才能；请求体只有 ref 与 reason；影响说明在读不到账户数时写「全部账户」', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-freezeUser').trigger('click')
    expect(q(w, 'danger-impact').text()).toContain('冻结该用户全部账户')
    expect(w.get('[data-testid="danger-dialog"] [data-testid="flags-title"]').text()).not.toContain('按页面查询')
    expect(disabled(w)).toBe(true)
    await input(w, 'field-user').setValue('4242')
    await fillCommon(w)
    await confirmWith(w, '4241')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '4242')
    expect(disabled(w)).toBe(false)
    const s = q(w, 'danger-request').text()
    expect(s).toContain('POST /api/pri/v1/admin/users/4242/freeze')
    expect(s).not.toContain('confirm')
    expect(JSON.parse(reqBody(w))).toEqual({ ref: 'INC-88', reason: '凭据被盗' })
  })

  it('用户号格式不对：具名错误；改用户号后要重新键入确认（确认词跟着变）', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-freezeUser').trigger('click')
    await input(w, 'field-user').setValue('42a')
    expect(q(w, 'field-user').text()).toContain('用户号必须是十进制正整数')
    await input(w, 'field-user').setValue('4242')
    await fillCommon(w)
    await confirmWith(w, '4242')
    await input(w, 'field-user').setValue('4243')
    expect(disabled(w)).toBe(true)
  })

  it('有 risk.read：影响说明写出账户数，并显示账户标志、身份状态与取样时间', async () => {
    const { wrapper: w } = await open(ADMIN_RISK)
    await q(w, 'open-freezeUser').trigger('click')
    await input(w, 'field-user').setValue('4244')
    await vi.waitFor(() => expect(has(w, 'flags-account-9002')).toBe(true))
    expect(q(w, 'danger-impact').text()).toContain('冻结该用户全部 2 个账户（先停身份、结束会话，再给各账户打标志）')
    expect(q(w, 'flags-account-9002').text()).toContain('风控组不可达')
    expect(has(w, 'flags-sampled')).toBe(true)
    expect(q(w, 'flags-identity').text()).toContain('正常')
  })

  it('成功：逐组结果全部确认；冻结后身份状态变为已冻结', async () => {
    const { wrapper: w } = await runFreeze(undefined, ADMIN_RISK)
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
    expect(q(w, 'outcome-1').text()).toContain('已生效')
    expect(q(w, 'outcome-2').text()).toContain('已生效')
    expect(has(w, 'danger-submit')).toBe(false)
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')).toHaveLength(0)
  })

  it('该用户没有账户（write-freeze-empty）：成功，写明没有账户标志需要设置', async () => {
    const { wrapper: w } = await runFreeze('write-freeze-empty')
    expect(q(w, 'freeze-no-accounts').text()).toContain('没有账户')
    expect(q(w, 'outcome-headline').exists()).toBe(false)
    expect(has(w, 'danger-submit')).toBe(false)
  })

  it('不带逐组结果的 9001（unavailable）：一律「状态未知，身份可能已冻结」，绝不写未发出，同键重放而非换键', async () => {
    const { wrapper: w } = await runFreeze('write-unavailable')
    const r = q(w, 'danger-result').text()
    expect(q(w, 'result-freeze_state_unknown').text()).toContain('状态未知，身份可能已冻结')
    expect(r).toContain('结果未知')
    expect(r).not.toContain('未发出')
    expect(r).not.toContain('会换新键')
    expect(q(w, 'danger-advice').text()).toContain('不要换新键')
    expect(has(w, 'danger-submit')).toBe(false)
    expect(has(w, 'danger-replay')).toBe(true) // 只能原键重放核对
  })

  it('审计降级的首次冻结也保守：不写未发出（冻结路由 9001 响应不可区分）', async () => {
    const { wrapper: w } = await runFreeze('write-audit-degraded')
    expect(has(w, 'result-freeze_state_unknown')).toBe(true)
    expect(has(w, 'result-audit_degraded')).toBe(false)
    expect(q(w, 'danger-result').text()).not.toContain('确定未发出')
  })

  it('unknown_group：身份已冻结但账户没打标志，专属告警与人工处置；未决记录挡住同一用户', async () => {
    const { wrapper: w } = await runFreeze('write-freeze-partial')
    expect(q(w, 'freeze-partial').text()).toContain('身份已冻结，但有账户落在后台不服务的风控组')
    expect(q(w, 'freeze-partial').text()).toContain('人工处理')
    expect(q(w, 'danger-advice').text()).toContain('需要人工处理')
    expect(q(w, 'danger-advice').text()).not.toContain('重放') // 后端重放必然再得 unknown_group，不建议重放
    expect(q(w, 'danger-result').text()).not.toContain('未发出')
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')).toHaveLength(1)
  })

  it('freeze_failed：专属文案，同键重复提交，不写未发出', async () => {
    const { wrapper: w } = await runFreeze('write-freeze-failed')
    expect(q(w, 'freeze-partial').text()).toContain('冻结没能确认')
    expect(q(w, 'freeze-partial').text()).toContain('不要换新键')
    expect(q(w, 'danger-result').text()).not.toContain('未发出')
  })

  it('冻结 6006：身份可能已冻结，不写未发出', async () => {
    const { wrapper: w } = await runFreeze('write-freeze-6006')
    expect(has(w, 'result-freeze_stale_unknown')).toBe(true)
    expect(q(w, 'danger-result').text()).not.toContain('未发出')
  })

  it('未决请求与锁：某用户未决不挡别的用户，也不挡该用户的解冻；冻结入口被挡时只能重放', async () => {
    const { wrapper: w } = await runFreeze('write-down')
    expect(q(w, 'result-unreachable').text()).toContain('结果未知')
    expect(has(w, 'danger-replay')).toBe(true)
    await q(w, 'danger-close').trigger('click')
    // 同一用户：被挡
    await q(w, 'open-freezeUser').trigger('click')
    await input(w, 'field-user').setValue('4242')
    expect(has(w, 'danger-blocked')).toBe(true)
    expect(has(w, 'danger-submit')).toBe(false)
    // 另一用户：不被挡（被挡的表单字段是禁用的，关掉重开再填）
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-freezeUser').trigger('click')
    await input(w, 'field-user').setValue('4250')
    expect(has(w, 'danger-blocked')).toBe(false)
    await fillCommon(w)
    await confirmWith(w, '4250')
    expect(disabled(w)).toBe(false)
    // 同一用户的解冻：另一个目标，不被挡
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-unfreezeUser').trigger('click')
    await input(w, 'field-user').setValue('4242')
    expect(has(w, 'danger-blocked')).toBe(false)
  })
})

describe('解冻用户', () => {
  async function runUnfreeze(scenario?: string, token = ADMIN) {
    const m = await open(token, scenario)
    await q(m.wrapper, 'open-unfreezeUser').trigger('click')
    await input(m.wrapper, 'field-user').setValue('4242')
    await fillCommon(m.wrapper, { ref: 'CASE-7', reason: '合规核实通过' })
    await confirmWith(m.wrapper, '4242')
    await submitBtn(m.wrapper).trigger('click')
    await flushPromises()
    return m
  }

  it('提交前就提示：只恢复身份，账户标志需逐个账户另行清除；请求体只有 ref 与 reason', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-unfreezeUser').trigger('click')
    expect(q(w, 'unfreeze-notice').text()).toContain('账户标志需逐个账户另行清除（见「账户限制标志」）')
    expect(q(w, 'danger-impact').text()).toContain('只恢复该用户的身份')
    await input(w, 'field-user').setValue('4242')
    await fillCommon(w, { ref: 'CASE-7', reason: '合规核实通过' })
    expect(q(w, 'danger-request').text()).toContain('POST /api/pri/v1/admin/users/4242/unfreeze')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '4242')
    expect(disabled(w)).toBe(false)
  })

  it('成功后再次提示逐账户清标志，并给出「去清除账户标志」入口；无 replayed；点入口打开清除表单（flags 为空）', async () => {
    const { wrapper: w } = await runUnfreeze()
    expect(q(w, 'unfreeze-done').text()).toContain('用户 4242 的身份已恢复')
    expect(q(w, 'unfreeze-done').text()).toContain('账户标志需逐个账户另行清除')
    expect(q(w, 'danger-result').text()).not.toContain('重放')
    expect(has(w, 'danger-submit')).toBe(false)
    await q(w, 'go-clear-flags').trigger('click')
    await flushPromises()
    expect(w.get('[role="dialog"]').text()).toContain('设置账户限制标志')
    expect(q(w, 'field-flags').text()).toContain('一个都没勾：将清除')
    expect(q(w, 'danger-request').text()).toContain('"flags": []')
    expect(has(w, 'unfreeze-done')).toBe(false)
  })

  it('没有 account.restrict 写权限：不给入口，写明请找有权限的同事', async () => {
    const { wrapper: w } = await open(ADMIN, undefined, withTiers(ADMIN, { 'account.restrict': 'read' }))
    await q(w, 'open-unfreezeUser').trigger('click')
    await input(w, 'field-user').setValue('4242')
    await fillCommon(w, { ref: 'CASE-7', reason: '合规核实通过' })
    await confirmWith(w, '4242')
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(has(w, 'go-clear-flags')).toBe(false)
    expect(q(w, 'clear-flags-noaccess').text()).toContain('请找有权限的同事清除')
  })

  it('结果未知（不可达）：不走重放（没有 replayed），靠回读；account-admin 无 risk.read 时写明不可用', async () => {
    const { wrapper: w } = await runUnfreeze('write-down')
    expect(q(w, 'result-unreachable').text()).toContain('结果未知')
    expect(has(w, 'danger-submit')).toBe(false)
    expect(has(w, 'danger-replay')).toBe(false)
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')[0].check).toBe('readback')
    expect(q(w, 'danger-advice').text()).toContain('仍是冻结，就清除未决记录后用新表单重提')
    expect(q(w, 'danger-advice').text()).not.toContain('重放')
    await q(w, 'danger-readback').trigger('click')
    await flushPromises()
    expect(q(w, 'readback-unavailable').text()).toContain('risk.read')
  })

  it('结果未知后有 risk.read：回读用户身份状态（reconcile），仍冻结就明说解冻没生效', async () => {
    const { wrapper: w } = await runUnfreeze('write-down', ADMIN_RISK)
    await q(w, 'danger-readback').trigger('click')
    await flushPromises()
    expect(q(w, 'readback-identity').text()).toContain('用户 4242 的身份已不是冻结')
  })

  it('unfreeze_failed：状态未知，不写未发出；审计降级首次＝确定没发出（可用同一个键再提交）', async () => {
    const m1 = await runUnfreeze('write-unfreeze-failed')
    expect(q(m1.wrapper, 'danger-result').text()).toContain('解冻未能确认')
    expect(q(m1.wrapper, 'danger-result').text()).not.toContain('未发出')
    document.body.innerHTML = ''
    const m2 = await runUnfreeze('write-audit-degraded')
    expect(q(m2.wrapper, 'result-audit_degraded').text()).toContain('确定未发出')
    expect(has(m2.wrapper, 'danger-submit')).toBe(true)
  })
})

describe('设置账户限制标志', () => {
  async function fillStatus(w: W, o: { account?: string; group?: string; flags?: string[] } = {}) {
    await q(w, 'open-setAccountStatus').trigger('click')
    await input(w, 'field-account').setValue(o.account ?? '9001')
    await input(w, 'field-group').setValue(o.group ?? '1')
    for (const f of o.flags ?? ['no-trade']) await w.get(`[data-testid="flag-${f}"]`).setValue(true)
    await fillCommon(w, { ref: 'CHG-1044', reason: 'fraud review' })
    await confirmWith(w, o.account ?? '9001')
  }

  it('请求体：整组替换的 flags（契约顺序）、version 是字符串、group 具体；确认词是账户号', async () => {
    const { wrapper: w } = await open()
    await fillStatus(w, { flags: ['no-deposit', 'no-trade'] })
    expect(disabled(w)).toBe(false)
    expect(q(w, 'version-note').text()).toContain('以提交时刻为准')
    expect(w.get('[data-testid="danger-dialog"] [data-testid="flags-title"]').text()).toContain('按页面查询框里的用户')
    const s = q(w, 'danger-request').text()
    expect(s).toContain('PUT /api/pri/v1/admin/accounts/9001/status')
    const body = JSON.parse(reqBody(w)) as Record<string, unknown>
    expect(body).toMatchObject({ ref: 'CHG-1044', reason: 'fraud review', group: '1', flags: ['no-trade', 'no-deposit'] })
    expect(typeof body['version']).toBe('string')
    expect(body['version']).toMatch(/^\d{13}$/)
    expect('confirm' in body).toBe(false)
  })

  it('输错账户号不能提交；group 不能填 all；账户号必须是十进制正整数', async () => {
    const { wrapper: w } = await open()
    await fillStatus(w)
    await confirmWith(w, '9002')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '9001')
    expect(disabled(w)).toBe(false)
    await input(w, 'field-group').setValue('all')
    expect(q(w, 'field-group').text()).toContain('必须指名一个具体的风控组')
    await confirmWith(w, '9001')
    expect(disabled(w)).toBe(true)
    await input(w, 'field-group').setValue('1')
    await input(w, 'field-account').setValue('90x1')
    expect(q(w, 'field-account').text()).toContain('账户号必须是十进制正整数')
  })

  it('一个标志都不勾＝清除：界面写明', async () => {
    const { wrapper: w } = await open()
    await fillStatus(w, { flags: [] })
    expect(q(w, 'field-flags').text()).toContain('将清除该账户的全部标志')
    expect(q(w, 'danger-request').text()).toContain('"flags": []')
  })

  it('成功：全部确认', async () => {
    const { wrapper: w } = await open()
    await fillStatus(w, { group: '1' })
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
  })

  it('6006 过期版本：写「有更新的待办，请重新读取后再提交」，不引导换新键，不要求重放；不留未决（新表单重来）', async () => {
    const { wrapper: w } = await open(ADMIN, 'write-6006')
    await fillStatus(w)
    await submitBtn(w).trigger('click')
    await flushPromises()
    const r = q(w, 'danger-result').text()
    expect(q(w, 'result-stale_version').text()).toContain('有更新的待办，请重新读取后再提交')
    expect(q(w, 'result-stale_version').text()).toContain('检查浏览器时钟')
    expect(r).not.toContain('会换新键')
    expect(r).not.toContain('重新确认并提交')
    expect(r).not.toContain('重放')
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')).toHaveLength(0)
    // 换新键：再提交时 version 取新时间、键重新生成（先重新键入确认）
    expect(w.get('[data-testid="danger-confirm-input"] input').element).toHaveProperty('value', '')
  })

  it('2014：就地提示无权限，不踢出；审计降级首次＝确定未发出，页头红色横幅', async () => {
    const m1 = await open(ADMIN, 'write-2014')
    await fillStatus(m1.wrapper)
    await submitBtn(m1.wrapper).trigger('click')
    await flushPromises()
    expect(has(m1.wrapper, 'result-forbidden')).toBe(true)
    expect(m1.session.authenticated).toBe(true)
    document.body.innerHTML = ''
    const m2 = await open(ADMIN, 'write-audit-degraded')
    await fillStatus(m2.wrapper)
    await submitBtn(m2.wrapper).trigger('click')
    await flushPromises()
    expect(q(m2.wrapper, 'result-audit_degraded').text()).toContain('确定未发出')
    expect(has(m2.wrapper, 'accounts-audit-banner')).toBe(true)
  })

  it('不同账户的未决互不挡', async () => {
    const { wrapper: w } = await open(ADMIN, 'write-down')
    await fillStatus(w)
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(has(w, 'danger-replay')).toBe(true)
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-setAccountStatus').trigger('click')
    await input(w, 'field-account').setValue('9001')
    expect(has(w, 'danger-blocked')).toBe(true)
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-setAccountStatus').trigger('click')
    await input(w, 'field-account').setValue('9002')
    expect(has(w, 'danger-blocked')).toBe(false)
    // 同一账户的处置是另一个目标
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-setAccountDisposition').trigger('click')
    await input(w, 'field-account').setValue('9001')
    expect(has(w, 'danger-blocked')).toBe(false)
  })

  it('resolves a trading account to its owner before reading identity and account flags', async () => {
    const base = createMockApi(() => ADMIN_RISK)
    const getAccount = vi.fn(async (): Promise<Awaited<ReturnType<AdminApi['getAccount']>>> => ({ status: 'ok', account: '2147483653', user_id: '4243', group: '1' }))
    const reconcile = vi.fn(base.reconcile)
    const { wrapper: w } = await open(ADMIN_RISK, undefined, { ...base, getAccount, reconcile })
    await input(w, 'lookup-user').setValue('2147483653')
    await vi.waitFor(() => expect(has(w, 'flags-account-9001')).toBe(true))
    expect(getAccount).toHaveBeenCalledExactlyOnceWith('2147483653')
    expect(reconcile).toHaveBeenCalledExactlyOnceWith('4243')
    expect(q(w, 'flags-identity').text()).toContain('4243')
    expect(q(w, 'flags-account-owner').text()).toContain('交易账户 2147483653 属于用户 4243')
    await q(w, 'open-freezeUser').trigger('click')
    expect((input(w, 'field-user').element as HTMLInputElement).value).toBe('')
  })

  it('explains an account missing from the directory and never passes its number as a user number', async () => {
    const base = createMockApi(() => ADMIN_RISK)
    const getAccount = vi.fn(async () => {
      throw new ApiError({ status: 422, errCode: 1001, errMsg: 'account_not_found: accountd has no such account', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'missing-account' })
    })
    const reconcile = vi.fn(base.reconcile)
    const { wrapper: w } = await open(ADMIN_RISK, undefined, { ...base, getAccount, reconcile })
    await input(w, 'lookup-user').setValue('2147483653')
    await vi.waitFor(() => expect(q(w, 'flags-error').text()).toContain('账户目录中没有这个交易账户'))
    expect(reconcile).not.toHaveBeenCalled()
  })

  it('ignores ownership arriving after the operator switches lookup types', async () => {
    const base = createMockApi(() => ADMIN_RISK)
    type Directory = Awaited<ReturnType<AdminApi['getAccount']>>
    let finish: ((account: Directory) => void) | undefined
    const late = new Promise<Directory>((resolve) => { finish = resolve })
    const getAccount = vi.fn(() => late)
    const reconcile = vi.fn(base.reconcile)
    const { wrapper: w } = await open(ADMIN_RISK, undefined, { ...base, getAccount, reconcile })
    await input(w, 'lookup-user').setValue('2147483653')
    await vi.waitFor(() => expect(getAccount).toHaveBeenCalledExactlyOnceWith('2147483653'))
    await w.get('[data-testid="flags-lookup-kind"] select').setValue('user')
    expect((input(w, 'lookup-user').element as HTMLInputElement).value).toBe('')
    await input(w, 'lookup-user').setValue('4243')
    finish?.({ status: 'ok', account: '2147483653', user_id: '6' })
    await vi.waitFor(() => expect(has(w, 'flags-account-9001')).toBe(true))
    expect(reconcile).toHaveBeenCalledExactlyOnceWith('4243')
    expect(has(w, 'flags-account-owner')).toBe(false)
  })

  it('reports a trading account with no owner without querying riskd', async () => {
    const base = createMockApi(() => ADMIN_RISK)
    const getAccount = vi.fn(async (): Promise<Awaited<ReturnType<AdminApi['getAccount']>>> => ({ status: 'ok', account: '2147483653' }))
    const reconcile = vi.fn(base.reconcile)
    const { wrapper: w } = await open(ADMIN_RISK, undefined, { ...base, getAccount, reconcile })
    await input(w, 'lookup-user').setValue('2147483653')
    await vi.waitFor(() => expect(q(w, 'flags-error').text()).toContain('没有关联的用户号'))
    expect(reconcile).not.toHaveBeenCalled()
  })

  it('refuses to display a reconciliation returned for a different owner', async () => {
    const base = createMockApi(() => ADMIN_RISK)
    const getAccount = vi.fn(async (): Promise<Awaited<ReturnType<AdminApi['getAccount']>>> => ({ status: 'ok', account: '2147483653', user_id: '6' }))
    const reconcile = vi.fn(async () => base.reconcile('4243'))
    const { wrapper: w } = await open(ADMIN_RISK, undefined, { ...base, getAccount, reconcile })
    await input(w, 'lookup-user').setValue('2147483653')
    await vi.waitFor(() => expect(q(w, 'flags-error').text()).toContain('无法确认用户身份和账户标志'))
    expect(reconcile).toHaveBeenCalledExactlyOnceWith('6')
    expect(has(w, 'flags-identity')).toBe(false)
    expect(has(w, 'flags-account-9001')).toBe(false)
  })

  it('页面上按用户查询：有 risk.read 才能读；账户行带「设置标志」，预填账户与组', async () => {
    const { wrapper: w } = await open(ADMIN_RISK)
    await w.get('[data-testid="flags-lookup-kind"] select').setValue('user')
    await w.get('[data-testid="lookup-user"] input').setValue('4243')
    await vi.waitFor(() => expect(has(w, 'flags-account-9001')).toBe(true))
    const sec = q(w, 'section-flags').text()
    expect(sec).toContain('no-trade')
    expect(sec).toContain('身份已冻结但账户没打标志')
    await q(w, 'flags-set-9001').trigger('click')
    expect((w.get('[data-testid="field-account"] input').element as HTMLInputElement).value).toBe('9001')
    expect((w.get('[data-testid="field-group"] input').element as HTMLInputElement).value).toBe('1')
  })

  it('page 上 account-admin 无 risk.read：写明无权读取，不发读请求', async () => {
    const reconcile = vi.fn()
    const base = createMockApi(() => ADMIN)
    const { wrapper: w } = await open(ADMIN, undefined, { ...base, reconcile })
    await w.get('[data-testid="lookup-user"] input').setValue('4243')
    await new Promise((r) => setTimeout(r, 350))
    expect(q(w, 'section-flags').text()).toContain('当前角色无权读取（需要 risk.read）')
    expect(reconcile).not.toHaveBeenCalled()
  })
})

describe('设置处置档位', () => {
  it('档位选项取自 OpenAPI 枚举；默认只许平仓；请求体带 tier 与字符串 version；确认词是账户号', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-setAccountDisposition').trigger('click')
    const opts = w.findAll('[data-testid="field-tier"] option').map((o) => o.attributes('value'))
    expect(opts).toEqual(['observe', 'reduce-only', 'freeze-withdraw', 'full-freeze'])
    expect(q(w, 'tier-desc').text()).toContain('no-trade')
    expect(q(w, 'disposition-note').text()).toContain('一名操作员的写')
    await input(w, 'field-account').setValue('9001')
    await input(w, 'field-group').setValue('1')
    await w.get('[data-testid="field-tier"] select').setValue('full-freeze')
    expect(q(w, 'tier-desc').text()).toContain('no-deposit')
    await fillCommon(w, { ref: 'INC-90', reason: 'suspicious withdrawals' })
    await confirmWith(w, '1')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '9001')
    expect(disabled(w)).toBe(false)
    const s = q(w, 'danger-request').text()
    expect(s).toContain('PUT /api/pri/v1/admin/accounts/9001/disposition')
    const body = JSON.parse(reqBody(w)) as Record<string, unknown>
    expect(body).toMatchObject({ group: '1', tier: 'full-freeze', ref: 'INC-90' })
    expect(typeof body['version']).toBe('string')
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
  })

  it('6006：同样是过期版本，不引导换新键', async () => {
    const { wrapper: w } = await open(ADMIN, 'write-6006')
    await q(w, 'open-setAccountDisposition').trigger('click')
    await input(w, 'field-account').setValue('9001')
    await input(w, 'field-group').setValue('1')
    await fillCommon(w)
    await confirmWith(w, '9001')
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'result-stale_version').text()).toContain('有更新的待办')
    expect(q(w, 'danger-result').text()).not.toContain('会换新键')
  })
})

describe('账户查询（账户服务读口）', () => {
  async function lookup(w: W, account: string) {
    await input(w, 'acct-account').setValue(account)
    await q(w, 'acct-load').trigger('click')
    await flushPromises()
  }
  it('查到用户与风控组；不自动填；点「填入」后各表单带上、仍可改', async () => {
    const { wrapper: w } = await open(ADMIN_RISK)
    await lookup(w, '9004')
    expect(q(w, 'account-lookup').text()).toContain('已开户')
    expect(q(w, 'acct-user').text()).toBe('1003')
    expect(q(w, 'acct-group').text()).toBe('2')
    // 没点之前表单不带值
    await q(w, 'open-setAccountStatus').trigger('click')
    expect((input(w, 'field-account').element as HTMLInputElement).value).toBe('')
    expect((input(w, 'field-group').element as HTMLInputElement).value).toBe('')
    await w.get('[data-testid="danger-close"]').trigger('click')
    await q(w, 'acct-fill').trigger('click')
    expect(has(w, 'acct-filled')).toBe(true)
    await q(w, 'open-setAccountStatus').trigger('click')
    expect((input(w, 'field-account').element as HTMLInputElement).value).toBe('9004')
    expect((input(w, 'field-group').element as HTMLInputElement).value).toBe('2')
    await input(w, 'field-group').setValue('1')
    expect((input(w, 'field-group').element as HTMLInputElement).value).toBe('1')
  })
  it('冻结用户表单带上查到的用户号', async () => {
    const { wrapper: w } = await open(ADMIN_RISK)
    await lookup(w, '9004')
    await q(w, 'acct-fill').trigger('click')
    await q(w, 'open-freezeUser').trigger('click')
    expect((input(w, 'field-user').element as HTMLInputElement).value).toBe('1003')
  })
  it('出错：账户不存在写明；读口不支持时具名降级、不能填入，手选照常', async () => {
    const a = await open(ADMIN_RISK)
    await lookup(a.wrapper, '1')
    expect(has(a.wrapper, 'acct-notfound')).toBe(true)
    expect(has(a.wrapper, 'acct-fill')).toBe(false)
    document.body.innerHTML = ''
    const b = await open(ADMIN_RISK, 'reads-not-supported')
    await lookup(b.wrapper, '9004')
    expect(q(b.wrapper, 'acct-not_supported').text()).toContain('账户服务暂不支持该读口')
    expect(has(b.wrapper, 'acct-fill')).toBe(false)
    await q(b.wrapper, 'open-setAccountStatus').trigger('click')
    await input(b.wrapper, 'field-group').setValue('2')
    expect((input(b.wrapper, 'field-group').element as HTMLInputElement).value).toBe('2')
  })
})
