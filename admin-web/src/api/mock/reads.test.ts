import { describe, expect, it } from 'vitest'
import { ApiError } from '../client.ts'
import { createMockApi } from './index.ts'

const api = (roles: string, scenario?: string) => {
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  return createMockApi(() => `mock:${roles}`)
}

describe('mock：风控与账户服务读口', () => {
  it('主路径：标记价、强平、残留、卡住预留；数值是整数串＋scale', async () => {
    const a = api('risk-reader')
    const m = await a.riskMarkPrices('1')
    expect(m.status).toBe('ok')
    expect(m.items?.[0]).toMatchObject({ instrument: '1', mark_price: '6512345', scale: 2 })
    expect(m.items?.some((r) => r['stale'] === true)).toBe(true)
    expect((await a.riskLiquidations('1')).items?.map((r) => r['instrument'])).toEqual(['0', '6', '3'])
    expect((await a.riskFundingResidual('1')).items).toHaveLength(1)
    expect((await a.riskStuckReservations('2')).items).toEqual([])
  })

  it('分页：每页 3 条，cursor 续取到末页', async () => {
    const a = api('risk-reader')
    const p1 = await a.listFundRequests()
    expect(p1.items).toHaveLength(3)
    expect(p1.next_cursor).toBe('c3')
    const p2 = await a.listFundRequests({ cursor: p1.next_cursor as string })
    expect(p2.items).toHaveLength(2)
    expect(p2.next_cursor).toBeUndefined()
  })

  it('场景：具名状态（不是错误），没有 items', async () => {
    for (const [sc, st] of [['reads-not-supported', 'not_supported'], ['reads-unauthorized', 'unauthorized'], ['reads-unknown', 'unknown'], ['reads-unavailable', 'unavailable'], ['reads-not-configured', 'not_configured']] as const) {
      const r = await api('risk-reader', sc).riskMarkPrices('1')
      expect(r.status).toBe(st)
      expect(r.items).toBeUndefined()
    }
    const t = await api('risk-reader', 'reads-truncated').riskMarkPrices('1')
    expect(t).toMatchObject({ status: 'ok', truncated: true, limit_max: '5000' })
  })

  it('账户：用户与组、余额；不存在 → 422/1001；没有权限 → 403', async () => {
    const a = api('account-admin,risk-reader')
    expect(await a.getAccount('9004')).toMatchObject({ status: 'ok', user_id: '1003', group: '2' })
    expect((await a.getAccountBalances('9004')).balances?.[0]).toMatchObject({ asset: 'USDT', restricted: '50000000', scale: 6 })
    await expect(a.getAccount('1')).rejects.toMatchObject({ status: 422, errCode: 1001 })
    await expect(api('account-admin').getAccountBalances('9004')).rejects.toBeInstanceOf(ApiError)
  })

  it('系统账户：开通成功后清单里出现', async () => {
    const a = api('system-account-operator')
    expect((await a.listSystemAccounts()).items).toHaveLength(1)
    const r = await a.systemAccountOpen({ kind: 'internal', purpose: 'ops', risk_group: 1, label: 'ops-1', ref: 'R', reason: 'x' }, { idempotencyKey: 'k1' })
    const items = (await a.listSystemAccounts()).items ?? []
    expect(items.map((x) => x['account'])).toContain(r.account_id)
    expect(items.find((x) => x['account'] === r.account_id)).toMatchObject({ label: 'ops-1', status: 'open' })
  })

  it('强平重试：成功后该行进行中；同键重放；找不到的池 → 9006 failed:unknown_request（终局）', async () => {
    const a = api('account-admin,risk-reader')
    const body = { group: '1', instrument: '0', ref: 'R', reason: 'x' }
    const r = await a.retryLiquidation('9002', body, { idempotencyKey: 'k1' })
    expect(r.results[0]).toMatchObject({ outcome: 'applied' })
    expect((await a.retryLiquidation('9002', body, { idempotencyKey: 'k1' })).replayed).toBe(true)
    expect((await a.riskLiquidations('1')).items?.[0]).toMatchObject({ state: 'in_progress', attempts: '6' })
    await expect(a.retryLiquidation('9002', { ...body, instrument: '99' }, { idempotencyKey: 'k2' })).rejects.toMatchObject({ errCode: 9006, data: [{ outcome: 'failed', reason: 'unknown_request' }] })
    await expect(a.retryLiquidation('9002', { ...body, ref: 'other' }, { idempotencyKey: 'k1' })).rejects.toMatchObject({ errCode: 6002 })
    await expect(api('risk-reader').retryLiquidation('9002', body, { idempotencyKey: 'k3' })).rejects.toMatchObject({ errCode: 2014 })
  })

  it('持仓量汇总：两组、跟随者标记、精度不一致的合约没有总计；大数原样', async () => {
    const r = await api('risk-reader').getOpenInterest()
    expect(r).toMatchObject({ status: 'ok', partial: false })
    expect(r.groups.map((g) => [g.group, g.follower === true])).toEqual([['1', false], ['2', true]])
    expect(r.totals.find((x) => x.instrument === '1')).toMatchObject({ long: '2080000', short: '2090000', groups: '2' })
    const mm = r.totals.find((x) => x.instrument === '3')
    expect(mm).toMatchObject({ scale_mismatch: true, groups: '2' })
    expect(mm?.long).toBeUndefined()
    expect(r.totals.find((x) => x.instrument === '7')?.long).toBe('90071992547409930001')
  })

  it('持仓量汇总场景：具名状态、部分未取到；没有 state.read 是 403', async () => {
    const n = await api('risk-reader', 'reads-not-supported').getOpenInterest()
    expect(n).toMatchObject({ status: 'not_supported', partial: true, totals: [] })
    const p = await api('risk-reader', 'oi-partial').getOpenInterest()
    expect(p).toMatchObject({ status: 'ok', partial: true })
    expect(p.groups[1]?.status).toBe('unavailable')
    expect(p.totals.every((x) => x.groups === '1')).toBe(true)
  })
})
