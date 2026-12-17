import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, UnreachableError, type AdminApi } from '../client.ts'
import type { OperationId } from '../generated/adminApi.ts'
import { PERMISSIONS, ROLE_NAMES } from '../generated/perms.ts'
import { mapError, classifyWriteOutcome } from '../errors.ts'
import { WRITE_SCENARIOS, WRITE_TIMEOUT_MS, derivedId, isWriteScenario } from './writes.ts'
import { createMockApi } from './index.ts'

const ALL = `mock:${ROLE_NAMES.join(',')}`
function make(scenario: string, token = ALL): AdminApi {
  window.history.replaceState(null, '', `/?scenario=${scenario}`)
  const a = createMockApi(() => token)
  window.history.replaceState(null, '', '/')
  return a
}
const halt = { ref: 'INC-1', reason: 'x', group: '1', scope: 'all' as const, confirm: 'HALT-ALL' as const }
const k = (n = 'k1') => ({ idempotencyKey: n })
const fails = async (p: Promise<unknown>) => (await p.then(() => null, (e: unknown) => e)) as ApiError

afterEach(() => vi.useRealTimers())

describe('mock 写：默认成功与幂等', () => {
  it('成功：全组 applied，带 derived_request_id；group=all 打到每个组', async () => {
    const a = make('normal')
    const r = await a.tradingHalt({ ...halt, group: 'all' }, k())
    expect(r).toMatchObject({ replayed: false, audit_degraded: false, ref: 'INC-1' })
    expect(r.derived_request_id).toMatch(/^adm-[0-9a-f]{6}$/)
    expect(r.results.map((x) => x.group)).toEqual(['1', '2'])
    expect(classifyWriteOutcome(r).allConfirmed).toBe(true)
    expect((await a.tradingHalt(halt, k('k2'))).results).toHaveLength(1)
  })
  it('同键同体＝replayed:true，同一个派生号', async () => {
    const a = make('normal')
    const r1 = await a.tradingHalt(halt, k())
    const r2 = await a.tradingHalt(halt, k())
    expect(r2.replayed).toBe(true)
    expect(r2.derived_request_id).toBe(r1.derived_request_id)
  })
  it('同键异体＝6002；换新键则成功', async () => {
    const a = make('normal')
    await a.tradingHalt(halt, k())
    const e = await fails(a.tradingHalt({ ...halt, reason: 'changed' }, k()))
    expect(e).toMatchObject({ errCode: 6002, status: 409 })
    await expect(a.tradingHalt({ ...halt, reason: 'changed' }, k('new'))).resolves.toMatchObject({ replayed: false })
  })
  it('不走幂等库的写：解冻、结案、取消、系统账户', async () => {
    const a = make('normal')
    expect(await a.unfreezeUser('42', { ref: 'r', reason: 'x' }, k())).toEqual({ user: '42', frozen: false, ref: 'r' })
    expect(await a.closeFundsRequest({ ref: 'r', reason: 'x', group: '1', request_id: 'q' }, k())).toMatchObject({ state: 'closed_not_applied' })
    expect(await a.cancelPending('adm-1-g1', { ref: 'r', reason: 'x' }, k())).toEqual({ intent_id: 'adm-1-g1', state: 'cancelled', in_flight: false })
    expect(await a.systemAccountOpen({ ref: 'r', reason: 'x', kind: 'system', purpose: 'p', risk_group: 1, label: 'l' }, k())).toMatchObject({ account_id: expect.any(String) })
  })
  it('其余写方法都可调', async () => {
    const a = make('normal')
    const base = { ref: 'r', reason: 'x', group: '1' }
    await a.serviceOpen(base, k('a'))
    await a.serviceClose({ ...base, confirm: 'CLOSE-SERVICE' }, k('b'))
    await a.tradingResume({ ...base, scope: 'all' }, k('c'))
    await a.tradingCloseOnly({ ...base, instrument: 'BTC' }, k('d'))
    await a.settlementPrice({ ...base, symbol: 'BTC', price: '1.5' }, k('e'))
    await a.marks({ ...base, symbol: 'BTC', price: '1.5' }, k('f'))
    await a.accountStatus('9001', { ...base, flags: ['no-trade'], version: '1' }, k('g'))
    await a.accountDisposition('9001', base, k('h'))
    await a.freezeUser('42', { ref: 'r', reason: 'x' }, k('i'))
    await a.ledgerAdjust({ ...base, account: '9', asset: 'USDT', bucket: 'trading', amount: '1' }, k('j'))
    await a.insuranceAdjust({ ...base, asset: 'USDT', amount: '1' }, k('l'))
    await a.releaseRestricted({ ...base, account: '9', asset: 'USDT', amount: '1' }, k('m'))
  })
  it('mock:super-admin 单独一个角色就能做全部业务写（超管拥有全部权限）', async () => {
    const a = make('normal', 'mock:super-admin')
    const base = { ref: 'r', reason: 'x', group: '1' }
    await a.tradingHalt({ ...halt }, k('a'))
    await a.tradingResume({ ...base, scope: 'all' }, k('b'))
    await a.serviceClose({ ...base, confirm: 'CLOSE-SERVICE' }, k('c'))
    await a.settlementPrice({ ...base, symbol: 'BTC', price: '1.5' }, k('d'))
    await a.marks({ ...base, symbol: 'BTC', price: '1.5' }, k('e'))
    await a.freezeUser('42', { ref: 'r', reason: 'x' }, k('f'))
    await a.ledgerAdjust({ ...base, account: '9', asset: 'USDT', bucket: 'trading', amount: '1' }, k('g'))
    await a.releaseRestricted({ ...base, account: '9', asset: 'USDT', amount: '1' }, k('h'))
    await a.systemAccountOpen({ ref: 'r', reason: 'x', kind: 'system', purpose: 'p', risk_group: 1, label: 'l' }, k('i'))
    expect(await a.cancelPending('adm-1-g1', { ref: 'r', reason: 'x' }, k('j'))).toMatchObject({ state: 'cancelled' })
    const w = await a.whoami()
    expect(w.permissions).toHaveLength(PERMISSIONS.length)
    expect(w.features.find((f) => f.id === 'risk.view')?.tier).toBe('read')
    expect(w.features.find((f) => f.id === 'trade.stop')?.tier).toBe('write')
  })
  it('没有权限＝2014（按令牌的角色真判）', async () => {
    const a = make('normal', 'mock:resumer')
    expect(await fails(a.tradingHalt(halt, k()))).toMatchObject({ errCode: 2014 })
    expect(await fails(a.riskFund())).toMatchObject({ errCode: 2014 })
    expect(await fails(a.reconcile('1'))).toMatchObject({ errCode: 2014 })
    expect(await fails(a.intents())).toMatchObject({ errCode: 2014 })
  })
})

describe('mock 写：场景', () => {
  const info = (e: unknown, op: OperationId = 'tradingHalt', isReplay = false) => mapError(e, { operationId: op, isReplay })

  it('场景名都登记在 isWriteScenario', () => {
    for (const s of WRITE_SCENARIOS) expect(isWriteScenario(s)).toBe(true)
    expect(isWriteScenario('normal')).toBe(false)
  })
  it('write-partial：9006，一组 applied 一组 pending；同键重放仍是它', async () => {
    const a = make('write-partial')
    const e = await fails(a.tradingHalt(halt, k()))
    expect(e).toMatchObject({ errCode: 9006, status: 502 })
    const i = info(e)
    expect(i.kind).toBe('partial_pending')
    expect(classifyWriteOutcome({ results: i.groupResults ?? [] }).kind).toBe('partial_pending')
    expect(await fails(a.tradingHalt(halt, k()))).toMatchObject({ errCode: 9006 })
    // 重放不重复登记意图
    const list = await a.intents({ idempotency_key: 'k1' })
    expect(list.items).toHaveLength(2)
  })
  it('write-unreachable-all：9001＋逐组数组（含字面 not_sent）', async () => {
    const e = await fails(make('write-unreachable-all').tradingHalt(halt, k()))
    expect(e).toMatchObject({ errCode: 9001, reason: 'all_unreachable' })
    expect(Array.isArray(e.data)).toBe(true)
    const i = info(e)
    expect(i).toMatchObject({ kind: 'all_unreachable', effect: 'pending' })
    expect(i.groupResults?.map((g) => g.reason)).toEqual(['not_connected', 'not_sent'])
  })
  it('write-failed：全部 failed', async () => {
    const e = await fails(make('write-failed').tradingHalt(halt, k()))
    expect(classifyWriteOutcome({ results: info(e).groupResults ?? [] }).kind).toBe('failed')
  })
  it('write-late：意图读口里出现 late_applied', async () => {
    const a = make('write-late')
    await fails(a.tradingHalt(halt, k()))
    const l = await a.intents({ derived_request_id: derivedId(`mock-${ROLE_NAMES.join('+')}|tradingHalt|{}|k1`) })
    expect(l.items.some((i) => i.late === 'late_applied')).toBe(true)
  })
  it('write-6003 数据是 {name,value}；write-3014 带 retry_after_ms；write-6006 按路由给原因', async () => {
    const e3 = await fails(make('write-6003').tradingHalt(halt, k()))
    expect(info(e3).kind).toBe('key_busy')
    expect(info(e3).busyRequestId).toBe('adm-9c3e42')
    const e14 = await fails(make('write-3014').tradingHalt(halt, k()))
    expect(info(e14)).toMatchObject({ kind: 'rate_limited', retryAfterMs: '2000' })
    const a = make('write-6006')
    expect(info(await fails(a.marks({ ref: 'r', reason: 'x', group: '1', symbol: 'B', price: '1' }, k())), 'setMark').kind).toBe('stale_version')
    const kinds = [
      ['cancelPending', await fails(a.cancelPending('i', { ref: 'r', reason: 'x' }, k())), 'cancel_terminal'],
      ['closeFundsRequest', await fails(a.closeFundsRequest({ ref: 'r', reason: 'x', group: '1', request_id: 'q' }, k())), 'close_refused'],
    ] as const
    for (const [op, e, kind] of kinds) expect(mapError(e, { operationId: op }).kind).toBe(kind)
    expect(info(await fails(a.accountStatus('9', { ref: 'r', reason: 'x', group: '1', flags: [], version: '1' }, k())), 'setAccountStatus').kind).toBe('stale_version')
  })
  it('write-freeze-6006：冻结 6006 文案与真实后端一致，归为身份可能已冻结；write-6006 对冻结路由同样', async () => {
    const a = make('write-freeze-6006')
    const e = await fails(a.freezeUser('42', { ref: 'r', reason: 'x' }, k()))
    expect(e).toMatchObject({ errCode: 6006 })
    expect(e.errMsg).toContain('send a newer version')
    expect(e.errMsg).not.toContain('already final')
    expect(mapError(e, { operationId: 'freezeUser' })).toMatchObject({ kind: 'freeze_stale_unknown', effect: 'unknown' })
    await expect(a.tradingHalt(halt, k())).resolves.toMatchObject({ replayed: false })
    const e2 = await fails(make('write-6006').freezeUser('42', { ref: 'r', reason: 'x' }, k()))
    expect(e2.errMsg).toContain('send a newer version')
  })
  it('write-approve-audit-degraded：批准路由审计降级，首次与重放都是状态未知；其余路由成功', async () => {
    const a = make('write-approve-audit-degraded')
    for (const isReplay of [false, true]) {
      const e = await fails(a.systemAccountOpen({ ref: 'r', reason: 'x', kind: 'system', purpose: 'p', risk_group: 1, label: 'l' }, k()))
      expect(e).toMatchObject({ errCode: 9001, reason: 'audit_degraded' })
      expect(mapError(e, { operationId: 'openSystemAccount', isReplay }).kind).toBe('approve_audit_unknown')
    }
    await expect(a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'all' }, k())).resolves.toMatchObject({ replayed: false })
  })
  it('write-2014、write-2013', async () => {
    expect(await fails(make('write-2014').tradingHalt(halt, k()))).toMatchObject({ errCode: 2014 })
    expect(await fails(make('write-2013').tradingHalt(halt, k()))).toMatchObject({ errCode: 2013 })
  })
  it('write-audit-degraded：首次＝未发出；重放＝状态未知；trading.halt 例外照常放行', async () => {
    const a = make('write-audit-degraded')
    const e = await fails(a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'all' }, k()))
    expect(e).toMatchObject({ errCode: 9001, reason: 'audit_degraded' })
    expect(mapError(e, { operationId: 'tradingResume' }).kind).toBe('audit_degraded')
    const e2 = await fails(a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'all' }, k()))
    expect(mapError(e2, { operationId: 'tradingResume', isReplay: true }).kind).toBe('audit_degraded_replay')
    expect(await a.tradingHalt(halt, k('h'))).toMatchObject({ audit_degraded: true })
    expect((await a.intents()).audit_degraded).toBe(true)
  })
  it('write-unavailable／write-internal：9001 无逐组数组', async () => {
    const u = await fails(make('write-unavailable').tradingHalt(halt, k()))
    expect(u.data).toBeUndefined()
    expect(info(u).kind).toBe('unavailable')
    expect(info(await fails(make('write-internal').tradingHalt(halt, k()))).kind).toBe('internal')
  })
  it('write-freeze-partial：冻结 9001 无逐组数组；其他路由照常成功', async () => {
    const a = make('write-freeze-partial')
    const e = await fails(a.freezeUser('42', { ref: 'r', reason: 'x' }, k()))
    expect(e).toMatchObject({ errCode: 9001, reason: 'unknown_group' })
    expect(e.data).toBeUndefined()
    expect(mapError(e, { operationId: 'freezeUser' }).kind).toBe('freeze_state_unknown')
    await expect(a.tradingHalt(halt, k())).resolves.toMatchObject({ replayed: false })
  })
  it('write-freeze-failed／write-unfreeze-failed／write-freeze-empty', async () => {
    const e = await fails(make('write-freeze-failed').freezeUser('42', { ref: 'r', reason: 'x' }, k()))
    expect(e).toMatchObject({ errCode: 9001, reason: 'freeze_failed' })
    expect(e.data).toBeUndefined()
    const u = await fails(make('write-unfreeze-failed').unfreezeUser('42', { ref: 'r', reason: 'x' }, k()))
    expect(mapError(u, { operationId: 'unfreezeUser' }).kind).toBe('unfreeze_failed')
    const empty = await make('write-freeze-empty').freezeUser('42', { ref: 'r', reason: 'x' }, k())
    expect(empty.results).toEqual([])
  })
  it('冻结与解冻随写操作改变 reconcile 里的身份状态；解冻不走幂等库（无 replayed）', async () => {
    const a = make('normal')
    expect((await a.reconcile('4242')).frozen).toBe(false)
    await a.freezeUser('4242', { ref: 'r', reason: 'x' }, k())
    expect((await a.reconcile('4242')).frozen).toBe(true)
    const r = await a.unfreezeUser('4242', { ref: 'r', reason: 'x' }, k())
    expect(r).toEqual({ user: '4242', frozen: false, ref: 'r' })
    expect('replayed' in r).toBe(false)
    expect((await a.reconcile('4242')).frozen).toBe(false)
  })
  it('account-admin 没有 risk.read：reconcile 得 2014', async () => {
    const e = await fails(make('normal', 'mock:account-admin').reconcile('4242'))
    expect(e.errCode).toBe(2014)
  })
  it('write-down：不可达；write-timeout：取消得 AbortError，否则超时按不可达', async () => {
    await expect(make('write-down').tradingHalt(halt, k())).rejects.toBeInstanceOf(UnreachableError)
    vi.useFakeTimers()
    const a = make('write-timeout')
    const c = new AbortController()
    const p1 = fails(a.tradingHalt(halt, { idempotencyKey: 'k', signal: c.signal }))
    c.abort()
    expect(((await p1) as unknown as DOMException).name).toBe('AbortError')
    const p2 = a.tradingHalt(halt, k()).catch((e: unknown) => e)
    await vi.advanceTimersByTimeAsync(WRITE_TIMEOUT_MS)
    expect(await p2).toBeInstanceOf(UnreachableError)
    vi.useRealTimers()
  })
})

describe('mock 读：riskFund、reconcile、intents', () => {
  const a = make('normal')
  it('riskFund：ok／unreachable／not_configured 三种，金额是字符串', async () => {
    const r = await a.riskFund()
    expect(r.groups.map((g) => g.status)).toEqual(['ok', 'unreachable', 'not_configured'])
    expect(r.groups[0]?.assets?.[0]?.equity).toBe('12500000123456')
    expect(r.groups[0]?.assets?.[1]?.equity).toBeUndefined()
  })
  it('reconcile：一致、冻结不一致、不可达、未知组、缺省', async () => {
    expect((await a.reconcile('4242')).consistent).toBe(true)
    expect((await a.reconcile('4243')).accounts[0]?.differences).toEqual(['frozen_identity_account_not_stopped'])
    expect((await a.reconcile('4244')).accounts.map((x) => x.status)).toEqual(['unreachable', 'not_configured'])
    expect((await a.reconcile('4245')).accounts[0]?.status).toBe('unknown_group')
  })
  it('intents：各过滤项', async () => {
    const all = await a.intents()
    expect(all.items.length).toBeGreaterThanOrEqual(7)
    expect(new Set(all.items.map((i) => i.state))).toEqual(new Set(['pending', 'applied', 'failed', 'superseded', 'cancelled']))
    expect(all.items.every((i) => i.derived_request_id.startsWith('adm-'))).toBe(true)
    expect((await a.intents({ intent_id: 'adm-9c3e42-g2' })).items).toHaveLength(1)
    expect((await a.intents({ derived_request_id: 'adm-5a1c20' })).items).toHaveLength(2)
    expect((await a.intents({ operator: 'mock-mark-operator' })).items).toHaveLength(1)
    expect((await a.intents({ resource: 'service' })).items).toHaveLength(1)
    expect((await a.intents({ state: 'pending' })).items.every((i) => i.state === 'pending')).toBe(true)
    expect((await a.intents({ idempotency_key: 'no-such' })).items).toEqual([])
  })
  it('intents：键集游标分页，不重不漏；非法参数 1001', async () => {
    const seen: string[] = []
    let cursor = ''
    let pages = 0
    do {
      const r = await a.intents({ limit: '3', ...(cursor ? { cursor } : {}) })
      seen.push(...r.items.map((i) => i.intent_id))
      cursor = r.next_cursor
      pages += 1
    } while (cursor)
    expect(pages).toBe(3)
    expect(new Set(seen).size).toBe(seen.length)
    expect(seen).toEqual((await a.intents()).items.map((i) => i.intent_id))
    expect(await fails(a.intents({ limit: '0' }))).toMatchObject({ errCode: 1001 })
    expect(await fails(a.intents({ limit: 'x' }))).toMatchObject({ errCode: 1001 })
    expect(await fails(a.intents({ limit: '201' }))).toMatchObject({ errCode: 1001 })
    expect(await fails(a.intents({ cursor: 'bogus' }))).toMatchObject({ errCode: 1001 })
    expect(await fails(a.intents({ state: 'weird' as never }))).toMatchObject({ errCode: 1001 })
  })
  it('写入后按 derived_request_id／idempotency_key 查得到，且是同一批', async () => {
    const b = make('normal')
    const r = await b.tradingHalt({ ...halt, group: 'all' }, k('zzz'))
    const byDerived = await b.intents({ derived_request_id: r.derived_request_id })
    const byKey = await b.intents({ idempotency_key: 'zzz' })
    expect(byDerived.items.map((i) => i.intent_id)).toEqual(r.results.map((x) => x.intent_id))
    expect(byKey.items).toEqual(byDerived.items)
  })
})
