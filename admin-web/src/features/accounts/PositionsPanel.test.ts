import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const CLOSER = 'mock:position-closer,risk-reader'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = CLOSER, scenario?: string, api?: AdminApi) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/accounts', { token, ...(api ? { api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'accounts-page')).toBe(true))
  await flushPromises()
  return m
}
async function load(w: W, account: string, group: string) {
  await input(w, 'pos-account').setValue(account)
  await input(w, 'pos-group').setValue(group)
  await q(w, 'pos-load').trigger('click')
  await flushPromises()
}
async function fillCommon(w: W) {
  await input(w, 'field-ref').setValue('INC-9')
  await w.get('[data-testid="field-reason"] textarea').setValue('自动强平卡住')
}
const confirmWith = (w: W, word: string) => w.get('[data-testid="danger-confirm-input"] input').setValue(word)
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
const disabled = (w: W) => submit(w).attributes('disabled') !== undefined
const body = (w: W) => w.get('[data-testid="danger-request"] pre').text()

async function startClose(w: W, account: string, group: string, inst: string, qty: string) {
  await load(w, account, group)
  await q(w, `pos-close-${inst}`).trigger('click')
  await flushPromises()
  if (qty === 'all') await q(w, 'close-qty-all').setValue(true)
  else await input(w, 'field-close-qty').setValue(qty)
  await fillCommon(w)
  await confirmWith(w, `${account}:${inst}`)
}
function withTiers(token: string, tiers: Record<string, 'none' | 'read' | 'write'>): AdminApi {
  const base = createMockApi(() => token)
  return { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: tiers[f.id] ?? f.tier })) }) }
}

describe('持仓与手工平仓面板：谁看得到', () => {
  it('account-admin 看不到该面板；超管看得到；读档只读时能看持仓、没有平仓按钮', async () => {
    const a = await open('mock:account-admin')
    expect(has(a.wrapper, 'section-positions')).toBe(false)
    const s = await open('mock:super-admin')
    expect(has(s.wrapper, 'section-positions')).toBe(true)
    const r = await open('mock:super-admin', undefined, withTiers('mock:super-admin', { 'position.close': 'read' }))
    expect(has(r.wrapper, 'section-positions')).toBe(true)
    expect(has(r.wrapper, 'positions-readonly')).toBe(true)
    await load(r.wrapper, '9002', '1')
    expect(has(r.wrapper, 'pos-row-1')).toBe(true)
    expect(has(r.wrapper, 'pos-close-1')).toBe(false)
    expect(has(r.wrapper, 'pos-manual')).toBe(false)
  })

  it('专用角色 position-closer 能进账户页，只有平仓面板，没有冻结等入口', async () => {
    const { wrapper: w } = await open('mock:position-closer')
    expect(has(w, 'section-positions')).toBe(true)
    expect(has(w, 'open-freezeUser')).toBe(false)
  })
})

describe('读持仓', () => {
  it('表里是风控的字符串原样；标记价过期与强平中被警示；as_of 与来源可见', async () => {
    const { wrapper: w } = await open()
    await load(w, '9002', '1')
    expect(q(w, 'pos-asof').text()).toContain('8812001')
    expect(q(w, 'pos-row-1').text()).toContain('65123.45')
    expect(has(w, 'pos-row-1') && q(w, 'pos-row-1').find('[data-testid="pos-stale"]').exists()).toBe(false)
    expect(q(w, 'pos-row-6').find('[data-testid="pos-stale"]').exists()).toBe(true)
    expect(q(w, 'pos-row-6').find('[data-testid="pos-liq"]').exists()).toBe(true)
    expect(q(w, 'pos-row-10').find('[data-testid="pos-nomark"]').exists()).toBe(true)
  })

  it('读口 not_supported：具名提示，表单仍可手工填合约', async () => {
    const n = await open(CLOSER, 'positions-not-supported')
    await load(n.wrapper, '9002', '1')
    expect(q(n.wrapper, 'pos-status-not_supported').text()).toContain('暂无持仓读口')
  })
})

describe('手工平仓', () => {
  it('短仓显示带符号的持仓和正的可平数量上限', async () => {
    const api = createMockApi(() => CLOSER)
    const getPositions = api.getPositions
    api.getPositions = async (...args) => {
      const reply = await getPositions(...args)
      return { ...reply, positions: (reply.positions ?? []).map(p => ({ ...p, qty: '-0.02000000' })) }
    }
    const { wrapper: w } = await open(CLOSER, undefined, api)
    await startClose(w, '9002', '1', '1', '0.01')
    expect(q(w, 'close-held').text()).toContain('-0.02000000')
    expect(q(w, 'field-close-qty').text()).toContain('不超过持仓 0.02000000')
    expect(disabled(w)).toBe(false)
  })

  it('部分数量：高危告警、键入 账户号:合约号 才能提交；成功后回执与持仓都更新', async () => {
    const { wrapper: w } = await open()
    await startClose(w, '9002', '1', '1', '0.5')
    expect(q(w, 'close-high-risk').text()).toContain('只减仓 IOC')
    expect(q(w, 'close-held').text()).toContain('2.000000')
    expect(JSON.parse(body(w))).toMatchObject({ group: '1', instrument: '1', qty: '0.5', ref: 'INC-9' })
    await confirmWith(w, '9002')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '9002:1')
    expect(disabled(w)).toBe(false)
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'close-applied').text()).toContain('已成交 0.500000')
    expect(q(w, 'close-applied').text()).toContain('成交均价 65090.88')
    expect(has(w, 'close-remaining')).toBe(false)
    await vi.waitFor(() => expect(q(w, 'pos-row-1').text()).toContain('1.500000'))
  })

  it('全部：请求体 qty 是 "all"', async () => {
    const { wrapper: w } = await open()
    await startClose(w, '9002', '1', '3', 'all')
    expect(JSON.parse(body(w)).qty).toBe('all')
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'close-applied')).toBe(true)
    await vi.waitFor(() => expect(has(w, 'pos-row-3')).toBe(false))
  })

  it('数量校验：超出持仓、超过精度、非正数、格式不对都不能提交', async () => {
    const { wrapper: w } = await open()
    await load(w, '9002', '1')
    await q(w, 'pos-close-1').trigger('click')
    await fillCommon(w)
    await confirmWith(w, '9002:1')
    for (const [v, code] of [['2.000001', 'close_qty_exceeds'], ['0.1234567', 'close_qty_scale'], ['0', 'close_qty_positive']] as const) {
      await input(w, 'field-close-qty').setValue(v)
      expect(disabled(w), v).toBe(true)
      expect(q(w, 'close-errors').find(`[data-code="${code}"]`).exists(), v).toBe(true)
    }
    await input(w, 'field-close-qty').setValue('2.000000')
    expect(disabled(w)).toBe(false)
  })

  it('拒绝原因具名：账户已资不抵债、没有参考价', async () => {
    const { wrapper: w } = await open()
    await startClose(w, '9003', '1', '3', 'all')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'close-refused-account_insolvent').text()).toContain('资不抵债')
    expect(q(w, 'close-refused-account_insolvent').text()).toContain('没有向市场下单')
    const m = await open()
    await startClose(m.wrapper, '9002', '1', '6', 'all')
    await submit(m.wrapper).trigger('click')
    await flushPromises()
    expect(q(m.wrapper, 'close-refused-no_band_reference').text()).toContain('没有参考价')
  })

  it('预览与告警文案：价格以实际成交价为准，可能只部分成交；不再提保险基金承担', async () => {
    const { wrapper: w } = await open()
    await load(w, '9002', '1')
    await q(w, 'pos-close-1').trigger('click')
    await flushPromises()
    const t = w.text()
    expect(t).toContain('以实际成交价为准，可能只部分成交')
    expect(t).toContain('只减仓 IOC')
    expect(t).not.toContain('不足由保险基金承担')
  })

  it('部分成交：已成交、成交均价、剩余都显示，并提示可再次提交；持仓重读，入口仍可用', async () => {
    const base = createMockApi(() => CLOSER)
    const getPositions = vi.fn(base.getPositions)
    const { wrapper: w } = await open(CLOSER, undefined, { ...base, getPositions })
    await startClose(w, '9004', '2', '6', 'all')
    expect(getPositions).toHaveBeenCalledTimes(1)
    await submit(w).trigger('click')
    await flushPromises()
    const t = q(w, 'close-applied').text()
    expect(t).toContain('已成交 40.000')
    expect(t).toContain('成交均价 147.726')
    expect(t).toContain('剩余 60.000')
    expect(q(w, 'close-remaining').text()).toContain('还剩 60.000 未平，可再次提交')
    expect(has(w, 'close-partial')).toBe(false)
    await vi.waitFor(() => expect(getPositions).toHaveBeenCalledTimes(2))
    await flushPromises()
    expect(q(w, 'pos-manual').attributes('disabled')).toBeUndefined()
    expect(q(w, 'pos-close-6').attributes('disabled')).toBeUndefined()
  })

  it('零成交：说明没有成交、全部仍未平，不假装平了', async () => {
    const { wrapper: w } = await open()
    await startClose(w, '9004', '2', '8', 'all')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'close-applied').text()).toContain('没有成交')
    expect(q(w, 'close-applied').text()).toContain('100.000')
  })

  it('守卫：双击提交只发一次请求；提交中字段锁定', async () => {
    const base = createMockApi(() => CLOSER)
    let release: () => void = () => {}
    const closePosition = vi.fn(async (...a: Parameters<AdminApi['closePosition']>) => {
      await new Promise<void>((r) => (release = r))
      return base.closePosition(...a)
    })
    const { wrapper: w } = await open(CLOSER, undefined, { ...base, closePosition })
    await startClose(w, '9002', '1', '1', '0.5')
    await submit(w).trigger('click')
    await submit(w).trigger('click')
    await flushPromises()
    expect(closePosition).toHaveBeenCalledTimes(1)
    expect(w.get('[data-testid="field-ref"] input').attributes('disabled')).toBeDefined()
    expect(w.get('[data-testid="field-close-qty"] input').attributes('disabled')).toBeDefined()
    expect(w.get('[data-testid="field-reason"] textarea').attributes('disabled')).toBeDefined()
    release()
    await flushPromises()
  })

  it('守卫：9001 结果未知后重放用同一个幂等键', async () => {
    const base = createMockApi(() => CLOSER)
    const keys: string[] = []
    const closePosition = vi.fn(async (...a: Parameters<AdminApi['closePosition']>) => (keys.push(a[2].idempotencyKey), base.closePosition(...a)))
    const { wrapper: w } = await open(CLOSER, undefined, { ...base, closePosition })
    await startClose(w, '9005', '1', '1', 'all')
    await submit(w).trigger('click')
    await flushPromises()
    await q(w, 'danger-replay').trigger('click')
    await flushPromises()
    expect(keys).toHaveLength(2)
    expect(keys[1]).toBe(keys[0])
  })

  it('9001 结果未知：保守文案不说未发出；同键重放收口为成功', async () => {
    const { wrapper: w } = await open()
    await startClose(w, '9005', '1', '1', 'all')
    await submit(w).trigger('click')
    await flushPromises()
    const t = q(w, 'result-position_unknown').text()
    expect(t).toContain('结果未知')
    expect(t).not.toMatch(/没有发出|未发出/)
    await q(w, 'danger-replay').trigger('click')
    await flushPromises()
    expect(has(w, 'close-applied')).toBe(true)
  })

  it('风控暂不支持手工平仓：具名提示，不是错误', async () => {
    const { wrapper: w } = await open(CLOSER, 'close-not-supported')
    await startClose(w, '9002', '1', '1', 'all')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'close-not-supported').text()).toContain('风控暂不支持手工平仓')
    expect(has(w, 'close-applied')).toBe(false)
  })
})
