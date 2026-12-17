import { describe, expect, it } from 'vitest'
import { createMockApi } from './index.ts'

const api = (roles = 'tier-pinner', scenario?: string) => {
  if (scenario) history.replaceState({}, '', `/?scenario=${scenario}`)
  const a = createMockApi(() => `mock:${roles}`)
  history.replaceState({}, '', '/')
  return a
}
const pin = (tier: string, ref = 'R') => ({ ref, reason: 'x', tier })
const un = { ref: 'R', reason: 'x' }
const reasonOf = (e: unknown) => ((e as { data: { name: string; value: string }[] }).data).find((d) => d.name === 'reason')?.value

describe('mock：用户等级', () => {
  it('种子：9001 已固定（7，规则 3）、9002 自动；等级值是字符串', async () => {
    const a = api()
    expect(await a.getAccountTier('9001')).toMatchObject({ status: 'ok', tier: '7', pinned: true, computed_tier: '3', pin: { operator: 'tara' } })
    expect(await a.getAccountTier('9002')).toMatchObject({ status: 'ok', tier: '3', pinned: false, pin: null })
    await expect(a.getAccountTier('1')).rejects.toMatchObject({ status: 422, errCode: 1001 })
  })

  it('pin 之后读到固定、unpin 之后恢复；同键重放 replayed、同键异体 6002', async () => {
    const a = api()
    const r = await a.pinAccountTier('9002', pin('12'), { idempotencyKey: 'k1' })
    expect(r).toMatchObject({ applied: true, result: 'applied', tier: '12', pinned: true, replayed: false })
    expect(await a.getAccountTier('9002')).toMatchObject({ tier: '12', pinned: true, pin: { operator: 'mock-tier-pinner' }, computed_tier: '3' })
    expect(await a.pinAccountTier('9002', pin('12'), { idempotencyKey: 'k1' })).toMatchObject({ replayed: true, tier: '12' })
    await expect(a.pinAccountTier('9002', pin('13'), { idempotencyKey: 'k1' })).rejects.toMatchObject({ errCode: 6002 })
    expect(await a.unpinAccountTier('9002', un, { idempotencyKey: 'k2' })).toMatchObject({ tier: '3', pinned: false })
    expect(await a.getAccountTier('9002')).toMatchObject({ tier: '3', pinned: false, pin: null })
  })

  it('9004 被账户服务拒绝（409/6006 reason=rejected）；9005 第一次结果未知（9001 tier_unknown），同键重试收口', async () => {
    const a = api()
    const e = await a.pinAccountTier('9004', pin('5'), { idempotencyKey: 'k3' }).catch((x: unknown) => x)
    expect(e).toMatchObject({ status: 409, errCode: 6006 })
    expect(reasonOf(e)).toBe('rejected')
    expect(await a.getAccountTier('9004')).toMatchObject({ pinned: false })
    await expect(a.pinAccountTier('9005', pin('9'), { idempotencyKey: 'k4' })).rejects.toMatchObject({ errCode: 9001, reason: 'tier_unknown' })
    expect(await a.getAccountTier('9005')).toMatchObject({ tier: '9', pinned: true })
    expect(await a.pinAccountTier('9005', pin('9'), { idempotencyKey: 'k4' })).toMatchObject({ replayed: true, tier: '9' })
  })

  it('权限：读要 risk.read，写要 tier.pin', async () => {
    await expect(api('account-admin').getAccountTier('9001')).rejects.toMatchObject({ errCode: 2014 })
    await expect(api('risk-reader').pinAccountTier('9002', pin('1'), { idempotencyKey: 'k5' })).rejects.toMatchObject({ errCode: 2014 })
    expect(await api('risk-reader').getAccountTier('9001')).toMatchObject({ status: 'ok' })
  })

  it('场景：not-supported 的读是具名状态、写是 200 applied:false；其余具名状态', async () => {
    const a = api('tier-pinner', 'tier-not-supported')
    expect(await a.getAccountTier('9001')).toMatchObject({ status: 'not_supported' })
    expect(await a.pinAccountTier('9002', pin('1'), { idempotencyKey: 'k6' })).toMatchObject({ applied: false, result: 'not_supported' })
    for (const [sc, st] of [['tier-unavailable', 'unavailable'], ['tier-unauthorized', 'unauthorized'], ['tier-unknown', 'unknown'], ['tier-not-configured', 'not_configured']] as const) {
      expect((await api('tier-pinner', sc).getAccountTier('9001')).status).toBe(st)
    }
  })
})
