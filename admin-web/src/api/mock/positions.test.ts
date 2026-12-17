import { describe, expect, it } from 'vitest'
import { ApiError } from '../client.ts'
import { createMockApi } from './index.ts'

const api = (roles = 'position-closer,risk-reader', scenario?: string) => {
  if (scenario) history.replaceState({}, '', `/?scenario=${scenario}`)
  const a = createMockApi(() => `mock:${roles}`)
  history.replaceState({}, '', '/')
  return a
}
const body = (instrument: string, qty: string, group = '1') => ({ ref: 'R', reason: 'x', group, instrument, qty })
const reasonOf = (e: unknown) => ((e as ApiError).data as { name: string; value: string }[]).find((d) => d.name === 'reason')?.value

describe('mock：持仓与手工平仓', () => {
  it('部分数量平仓后持仓减少；all 之后该合约消失；同键重放收口、同键异体 6002', async () => {
    const a = api()
    expect((await a.getPositions('9002', '1')).positions).toHaveLength(4)
    const r = await a.closePosition('9002', body('1', '0.5'), { idempotencyKey: 'k1' })
    expect(r).toMatchObject({ applied: true, outcome: { filled_qty: '0.500000', remaining_qty: '0.000000', avg_price: '65090.88' } })
    expect((await a.getPositions('9002', '1')).positions?.[0]?.qty).toBe('1.500000')
    expect(await a.closePosition('9002', body('1', '0.5'), { idempotencyKey: 'k1' })).toMatchObject({ replayed: true })
    expect((await a.getPositions('9002', '1')).positions?.[0]?.qty).toBe('1.500000')
    await expect(a.closePosition('9002', body('1', '0.6'), { idempotencyKey: 'k1' })).rejects.toMatchObject({ errCode: 6002 })
    await a.closePosition('9002', body('1', 'all'), { idempotencyKey: 'k2' })
    expect((await a.getPositions('9002', '1')).positions?.map((p) => p.instrument)).toEqual(['3', '6', '10'])
  })

  it('各拒绝原因：6006 带 data.reason；账户不存在是 422/1001', async () => {
    const a = api()
    const cases: [string, string, string, string][] = [
      ['9002', '6', 'all', 'no_band_reference'],
      ['9003', '3', 'all', 'account_insolvent'],
      ['9002', '2', 'all', 'no_position'],
      ['9002', '3', '11', 'qty_exceeds'],
      ['9002', '10', 'all', 'instrument_delisted'],
    ]
    for (const [acct, inst, qty, want] of cases) {
      const e = await a.closePosition(acct, body(inst, qty), { idempotencyKey: `k-${acct}-${inst}` }).catch((x: unknown) => x)
      expect(e, want).toMatchObject({ status: 409, errCode: 6006 })
      expect(reasonOf(e)).toBe(want)
    }
    const e = await a.closePosition('9999', body('1', 'all'), { idempotencyKey: 'kx' }).catch((x: unknown) => x)
    expect(e).toMatchObject({ status: 422, errCode: 1001 })
    expect(reasonOf(e)).toBe('account_not_found')
  })

  it('部分成交：200 带 filled／remaining／avg_price，持仓只减成交的部分，同键重放是同一个答案；可再次提交', async () => {
    const a = api()
    const r = await a.closePosition('9004', body('6', 'all', '2'), { idempotencyKey: 'kp' })
    expect(r).toMatchObject({ applied: true, result: 'applied', outcome: { filled_qty: '40.000', remaining_qty: '60.000', avg_price: '147.726' } })
    expect(JSON.stringify(r)).not.toMatch(/settled_qty|fund_drawn|mark_price/)
    expect(await a.closePosition('9004', body('6', 'all', '2'), { idempotencyKey: 'kp' })).toMatchObject({ replayed: true, outcome: { filled_qty: '40.000', remaining_qty: '60.000' } })
    expect((await a.getPositions('9004', '2')).positions?.[0]?.qty).toBe('60.000')
    // 剩余再提交一次：新键，又成交 40.000
    expect(await a.closePosition('9004', body('6', 'all', '2'), { idempotencyKey: 'kp2' })).toMatchObject({ outcome: { filled_qty: '40.000', remaining_qty: '20.000' } })
  })

  it('零成交：200，filled_qty 为 0、全部剩余、没有成交均价，持仓不变', async () => {
    const a = api()
    const r = await a.closePosition('9004', body('8', 'all', '2'), { idempotencyKey: 'kz' })
    expect(r).toMatchObject({ applied: true, outcome: { filled_qty: '0.000', remaining_qty: '100.000', avg_price: '' } })
    expect((await a.getPositions('9004', '2')).positions?.map((p) => p.qty)).toEqual(['100.000', '100.000'])
  })

  it('结果未知：第一次 9001 force_close_unknown（其实已结算），同键重放收口且不二次结算', async () => {
    const a = api()
    const e = await a.closePosition('9005', body('1', 'all'), { idempotencyKey: 'ku' }).catch((x: unknown) => x)
    expect(e).toMatchObject({ errCode: 9001, reason: 'force_close_unknown' })
    expect((await a.getPositions('9005', '1')).positions).toHaveLength(0)
    expect(await a.closePosition('9005', body('1', 'all'), { idempotencyKey: 'ku' })).toMatchObject({ applied: true, replayed: true })
  })

  it('场景：not_supported（读与写）；权限：没有 risk.read 读不了（account-admin）、没有 position.close 平不了', async () => {
    expect(await api('position-closer,risk-reader', 'positions-not-supported').getPositions('9002', '1')).toMatchObject({ status: 'not_supported' })
    expect(await api('position-closer,risk-reader', 'close-not-supported').closePosition('9002', body('1', 'all'), { idempotencyKey: 'k' })).toMatchObject({ applied: false, result: 'not_supported' })
    await expect(api('account-admin').getPositions('9002', '1')).rejects.toMatchObject({ errCode: 2014 })
    await expect(api('account-admin,risk-reader').closePosition('9002', body('1', 'all'), { idempotencyKey: 'k' })).rejects.toMatchObject({ errCode: 2014 })
  })
})
