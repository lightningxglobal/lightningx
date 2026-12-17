import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { UnreachableError, type AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token: string, o: { scenario?: string; api?: AdminApi } = {}) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', o.scenario ? `/?scenario=${o.scenario}` : '/')
  const m = await mountApp('/funds', { token, ...(o.api ? { api: o.api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'funds-page')).toBe(true))
  await flushPromises()
  return m
}
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
async function common(w: W, word: string) {
  await w.get('[data-testid="field-ref"] input').setValue('ADJ-1')
  await w.get('[data-testid="field-reason"] textarea').setValue('对账差异')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}
async function ledger(w: W, f: { account?: string; group?: string; asset?: string; bucket?: string; amount?: string }) {
  await w.get('[data-testid="field-account"] input').setValue(f.account ?? '9001')
  await w.get('[data-testid="field-group"] input').setValue(f.group ?? '1')
  await w.get('[data-testid="field-asset"] input').setValue(f.asset ?? 'USDT')
  await w.get('[data-testid="field-bucket"] select').setValue(f.bucket ?? 'trading')
  await w.get('[data-testid="field-amount"] input').setValue(f.amount ?? '10')
}

describe('资金页：按功能档位显隐', () => {
  it('adjuster：调账与保险基金入口；释放与结案区写「无权限」', async () => {
    const { wrapper: w } = await open('mock:adjuster')
    expect(has(w, 'open-adjustLedger')).toBe(true)
    expect(has(w, 'open-adjustInsurance')).toBe(true)
    expect(has(w, 'open-releaseRestricted')).toBe(false)
    expect(has(w, 'open-closeFundsRequest')).toBe(false)
    expect(has(w, 'noaccess-release')).toBe(true)
    expect(has(w, 'noaccess-close')).toBe(true)
    expect(has(w, 'funds-gap')).toBe(true)
  })
  it('restricted-releaser／funds-closer 各只有自己的入口', async () => {
    const a = await open('mock:restricted-releaser')
    expect(a.wrapper.findAll('[data-testid^="open-"]').map((e) => e.attributes('data-testid'))).toEqual(['open-releaseRestricted'])
    document.body.innerHTML = ''
    const b = await open('mock:funds-closer')
    expect(b.wrapper.findAll('[data-testid^="open-"]').map((e) => e.attributes('data-testid'))).toEqual(['open-closeFundsRequest'])
  })
  it('read 档：没有写入口，显示只读提示', async () => {
    const base = createMockApi(() => 'mock:adjuster')
    const api: AdminApi = { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: f.id === 'funds.adjust' ? ('read' as const) : f.tier })) }) }
    const { wrapper: w } = await open('mock:adjuster', { api })
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
    expect(has(w, 'read-only-notice')).toBe(true)
  })
  it('保险基金权益只有 risk.read 才读：没有这项权限显示原因，有则列出各组', async () => {
    const a = await open('mock:adjuster')
    expect(has(a.wrapper, 'funds-fund-noperm')).toBe(true)
    document.body.innerHTML = ''
    const b = await open('mock:adjuster,risk-reader')
    await vi.waitFor(() => expect(has(b.wrapper, 'funds-fund-list')).toBe(true))
    expect(has(b.wrapper, 'fund-1-USDT')).toBe(true)
  })
})

describe('佣金账户', () => {
  it('以账本水位和原始精度显示佣金，账本不可用时不显示余额', async () => {
    const api = createMockApi(() => 'mock:risk-reader')
    const read = vi.spyOn(api, 'getCommissionBalances')
      .mockResolvedValueOnce({ status: 'ok', as_of: '3/42', source: 'ledger/group-1', items: [{ asset: 'USDT', amount: '1234567890123456789', scale: '6' }] })
      .mockResolvedValueOnce({ status: 'unavailable', unavailable: 'ledger_snapshot_unusable' })
      .mockResolvedValue({ status: 'ok', items: [] })
    const { wrapper: w } = await open('mock:risk-reader', { api })
    await vi.waitFor(() => expect(has(w, 'commission-balances-asof')).toBe(true))
    expect(has(w, 'read-only-notice')).toBe(true)
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
    expect(read).toHaveBeenCalledWith('1', undefined)
    expect(q(w, 'commission-balances-asof').text()).toContain('3/42')
    expect(q(w, 'commission-balances-table').text()).toContain('1,234,567,890,123.456789')
    await q(w, 'commission-balances-reload').trigger('click')
    await vi.waitFor(() => expect(has(w, 'commission-balances-unavailable')).toBe(true))
    expect(has(w, 'commission-balances-table')).toBe(false)
    expect(has(w, 'commission-balances-empty')).toBe(false)
    await q(w, 'commission-balances-reload').trigger('click')
    await vi.waitFor(() => expect(has(w, 'commission-balances-empty')).toBe(true))
    expect(has(w, 'commission-balances-unavailable')).toBe(false)
  })

  it('切换风控组时只显示所选组的佣金', async () => {
    const api = createMockApi(() => 'mock:risk-reader')
    const read = vi.spyOn(api, 'getCommissionBalances')
    const { wrapper: w } = await open('mock:risk-reader', { api })
    await vi.waitFor(() => expect(has(w, 'commission-balances-table')).toBe(true))
    await w.get('[data-testid="commission-balances-group"] select').setValue('2')
    await vi.waitFor(() => expect(has(w, 'commission-balances-empty')).toBe(true))
    expect(read).toHaveBeenLastCalledWith('2', undefined)
    expect(has(w, 'commission-balances-table')).toBe(false)
  })

  it('缺少 risk.read 时不发佣金查询', async () => {
    const api = createMockApi(() => 'mock:adjuster')
    const read = vi.spyOn(api, 'getCommissionBalances')
    const { wrapper: w } = await open('mock:adjuster', { api })
    expect(has(w, 'commission-balances-noperm')).toBe(true)
    expect(read).not.toHaveBeenCalled()
  })
})

describe('调账', () => {
  it('完整流程：金额可为负、字符串原样发出；成功后全部确认', async () => {
    const base = createMockApi(() => 'mock:adjuster')
    const spy = vi.spyOn(base, 'ledgerAdjust')
    const { wrapper: w } = await open('mock:adjuster', { api: base })
    await q(w, 'open-adjustLedger').trigger('click')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await ledger(w, { amount: '-12.345678' })
    await common(w, '9001')
    expect(has(w, 'write-errors')).toBe(false)
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').text()).toContain('全部确认'))
    expect(spy.mock.calls[0]?.[0]).toEqual({ ref: 'ADJ-1', reason: '对账差异', group: '1', account: '9001', asset: 'USDT', bucket: 'trading', amount: '-12.345678' })
  })
  it('金额校验：零、指数、超精度、正号都不能提交；未选账桶不能提交', async () => {
    const { wrapper: w } = await open('mock:adjuster')
    await q(w, 'open-adjustLedger').trigger('click')
    await ledger(w, { amount: '0' })
    await common(w, '9001')
    expect(q(w, 'write-errors').text()).toContain('不能为 0')
    expect(submit(w).attributes('disabled')).toBeDefined()
    for (const [v, text] of [['1e3', '格式不对'], ['+5', '格式不对'], ['1.1234567', '小数位超出精度']] as const) {
      await w.get('[data-testid="field-amount"] input').setValue(v)
      expect(q(w, 'write-errors').text(), v).toContain(text)
      expect(submit(w).attributes('disabled'), v).toBeDefined()
    }
    await w.get('[data-testid="field-amount"] input').setValue('1')
    await w.get('[data-testid="field-bucket"] select').setValue('')
    expect(submit(w).attributes('disabled')).toBeDefined()
  })
  it('账户号必须是十进制正整数；目标组不能是 all', async () => {
    const { wrapper: w } = await open('mock:adjuster')
    await q(w, 'open-adjustLedger').trigger('click')
    await ledger(w, { account: '90x1', group: 'all' })
    await common(w, '90x1')
    expect(submit(w).attributes('disabled')).toBeDefined()
    expect(w.get('[role="dialog"]').text()).toContain('账户号必须是十进制正整数')
    expect(w.get('[role="dialog"]').text()).toContain('必须指名一个具体的风控组')
  })
  it('出错路径：结果未知（后端不可达）时进未决请求，提示重放核对、不换键', async () => {
    const { wrapper: w } = await open('mock:adjuster', { scenario: 'write-down' })
    await q(w, 'open-adjustLedger').trigger('click')
    await ledger(w, {})
    await common(w, '9001')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'danger-advice')).toBe(true))
    expect(q(w, 'danger-advice').text()).toContain('重放')
    expect(has(w, 'danger-replay')).toBe(true) // 原键原体重放核对；换新键重提被挡
    await w.get('[data-testid="danger-close"]').trigger('click')
    await q(w, 'open-adjustLedger').trigger('click')
    await ledger(w, {})
    expect(has(w, 'danger-blocked')).toBe(true)
    expect(has(w, 'danger-replay')).toBe(true)
  })
})

describe('保险基金、释放受限资金、结案', () => {
  it('保险基金：资产必填、金额可为负；成功', async () => {
    const base = createMockApi(() => 'mock:adjuster')
    const spy = vi.spyOn(base, 'insuranceAdjust')
    const { wrapper: w } = await open('mock:adjuster', { api: base })
    await q(w, 'open-adjustInsurance').trigger('click')
    await w.get('[data-testid="field-group"] input').setValue('1')
    await w.get('[data-testid="field-asset"] input').setValue('USDT')
    await w.get('[data-testid="field-amount"] input').setValue('-100')
    await common(w, 'USDT')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').text()).toContain('全部确认'))
    expect(spy.mock.calls[0]?.[0]).toMatchObject({ group: '1', asset: 'USDT', amount: '-100' })
  })
  it('释放受限资金：金额输入框只收正数字符（负号被过滤），零被拒', async () => {
    const base = createMockApi(() => 'mock:restricted-releaser')
    const spy = vi.spyOn(base, 'releaseRestricted')
    const { wrapper: w } = await open('mock:restricted-releaser', { api: base })
    await q(w, 'open-releaseRestricted').trigger('click')
    await w.get('[data-testid="field-account"] input').setValue('9001')
    await w.get('[data-testid="field-group"] input').setValue('1')
    await w.get('[data-testid="field-asset"] input').setValue('USDT')
    await w.get('[data-testid="field-amount"] input').setValue('-5')
    expect((w.get('[data-testid="field-amount"] input').element as HTMLInputElement).value).toBe('5')
    await w.get('[data-testid="field-amount"] input').setValue('0.0')
    expect(q(w, 'write-errors').text()).toContain('不能为 0')
    await w.get('[data-testid="field-amount"] input').setValue('5.5')
    await common(w, '9001')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').text()).toContain('全部确认'))
    expect(spy.mock.calls[0]?.[0]).toMatchObject({ account: '9001', asset: 'USDT', amount: '5.5' })
  })
  it('结案：回执写明「已结案、未应用」；account 空时不发；请求号必填', async () => {
    const base = createMockApi(() => 'mock:funds-closer')
    const spy = vi.spyOn(base, 'closeFundsRequest')
    const { wrapper: w } = await open('mock:funds-closer', { api: base })
    await q(w, 'open-closeFundsRequest').trigger('click')
    await w.get('[data-testid="field-group"] input').setValue('1')
    await common(w, 'REQ-9')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="field-request-id"] input').setValue('REQ-9')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'close-receipt')).toBe(true))
    expect(q(w, 'close-receipt').text()).toContain('已结案、未应用')
    expect(spy.mock.calls[0]?.[0]).toEqual({ ref: 'ADJ-1', reason: '对账差异', group: '1', request_id: 'REQ-9' })
  })
  it('结案出错：6006 显示「现在不能结案」', async () => {
    const { wrapper: w } = await open('mock:funds-closer', { scenario: 'write-6006' })
    await q(w, 'open-closeFundsRequest').trigger('click')
    await w.get('[data-testid="field-group"] input').setValue('1')
    await w.get('[data-testid="field-request-id"] input').setValue('REQ-9')
    await common(w, 'REQ-9')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'result-close_refused')).toBe(true))
  })
})

describe('账户服务读口：余额与受限资金、待结案资金请求', () => {
  const READER = 'mock:funds-closer,risk-reader'
  it('余额：按账户读，按精度显示，受限资金单列；账户不存在写明、不是不支持', async () => {
    const { wrapper: w } = await open(READER)
    expect(has(w, 'bal-idle')).toBe(true)
    await w.get('[data-testid="bal-account"] input').setValue('9004')
    await q(w, 'bal-load').trigger('click')
    await vi.waitFor(() => expect(has(w, 'bal-row-USDT')).toBe(true))
    expect(q(w, 'bal-row-USDT').text()).toContain('1,000,009.002000')
    expect(q(w, 'bal-row-USDT').text()).toContain('50.000000')
    expect(q(w, 'bal-row-BTC').text()).toContain('0.00150000')
    await w.get('[data-testid="bal-account"] input').setValue('1')
    await q(w, 'bal-load').trigger('click')
    await vi.waitFor(() => expect(has(w, 'bal-notfound')).toBe(true))
    expect(has(w, 'bal-row-USDT')).toBe(false)
  })
  it('待结案请求：分页追加；有结案写档才有「结案」，点它带出请求号与账户、组留给操作员', async () => {
    const { wrapper: w } = await open(READER)
    await vi.waitFor(() => expect(has(w, 'req-row-fr-1001')).toBe(true))
    expect(q(w, 'req-row-fr-1002').text()).toContain('2,500.000000')
    expect(q(w, 'req-row-fr-1001').text()).toContain('账本记录重复')
    expect(q(w, 'req-close-fr-1001').attributes('disabled')).toBeDefined()
    expect(has(w, 'req-row-fr-1004')).toBe(false)
    await q(w, 'req-more').trigger('click')
    await vi.waitFor(() => expect(has(w, 'req-row-fr-1005')).toBe(true))
    expect(has(w, 'req-more')).toBe(false)
    await q(w, 'req-close-fr-1002').trigger('click')
    await flushPromises()
    expect((w.get('[data-testid="field-request-id"] input').element as HTMLInputElement).value).toBe('fr-1002')
    expect((w.get('[data-testid="field-group"] input').element as HTMLInputElement).value).toBe('')
  })
  it('只读角色：看得到列表，没有「结案」；没有 risk.read 的写明原因', async () => {
    const a = await open('mock:adjuster,risk-reader')
    await vi.waitFor(() => expect(has(a.wrapper, 'req-row-fr-1001')).toBe(true))
    expect(has(a.wrapper, 'req-close-fr-1001')).toBe(false)
    document.body.innerHTML = ''
    const b = await open('mock:adjuster')
    expect(has(b.wrapper, 'bal-noperm')).toBe(true)
    expect(has(b.wrapper, 'req-noperm')).toBe(true)
  })
  it('具名降级：账户服务不支持时两块都写明，不当空', async () => {
    const { wrapper: w } = await open(READER, { scenario: 'reads-not-supported' })
    await vi.waitFor(() => expect(has(w, 'req-not_supported')).toBe(true))
    expect(q(w, 'req-not_supported').text()).toContain('账户服务暂不支持该读口')
    expect(has(w, 'req-empty')).toBe(false)
    await w.get('[data-testid="bal-account"] input').setValue('9004')
    await q(w, 'bal-load').trigger('click')
    await vi.waitFor(() => expect(has(w, 'bal-not_supported')).toBe(true))
  })
  it('出错：读口抛错只影响自己', async () => {
    const base = createMockApi(() => READER)
    const { wrapper: w } = await open(READER, {
      api: {
        ...base,
        listFundRequests: async () => {
          throw new UnreachableError()
        },
      },
    })
    await vi.waitFor(() => expect(has(w, 'req-error')).toBe(true))
    expect(has(w, 'funds-balances')).toBe(true)
  })
})
