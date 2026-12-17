import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { nextTick } from 'vue'
import type { AdminApi } from '../../api/client.ts'
import { ApiError } from '../../api/client.ts'
import { setApi } from '../../api/index.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { ACTIONS } from './actions.ts'
import { resetUnresolved, sameOperator, UNRESOLVED_KEY, useUnresolved } from './unresolved.ts'
import { useDangerousAction } from './useDangerousAction.ts'

async function setup(opts: { scenario?: string; token?: string } = {}) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', opts.scenario ? `/?scenario=${opts.scenario}` : '/')
  setActivePinia(createPinia())
  const session = useSessionStore()
  const base = createMockApi(() => session.loginName)
  const calls: { key: string; body: unknown }[] = []
  const api: AdminApi = {
    ...base,
    tradingHalt: vi.fn(async (b, o) => {
      calls.push({ key: o.idempotencyKey, body: structuredClone(b) })
      return base.tradingHalt(b, o)
    }),
  }
  setApi(api)
  await session.login(opts.token ?? 'mock:emergency-stopper', 'demo-password')
  let n = 0
  const action = useDangerousAction({ newKey: () => `key-${++n}` })
  return { session, api, calls, action }
}

function fill(a: ReturnType<typeof useDangerousAction>, o: { ref?: string; reason?: string } = {}) {
  a.form.ref = o.ref ?? 'INC-42'
  a.form.reason = o.reason ?? '演练'
  a.form.typed = a.confirmWord.value
}

beforeEach(() => localStorage.clear())
afterEach(() => {
  history.replaceState({}, '', '/')
  vi.restoreAllMocks()
})

describe('useDangerousAction：校验与键入确认', () => {
  it('键入不匹配（含大小写、前后空格）不能提交；匹配后才能', async () => {
    const { action: a, calls } = await setup()
    a.begin('haltAll')
    a.form.ref = 'INC-42'
    a.form.reason = '演练'
    for (const bad of ['', 'halt-all', 'HALT-ALL ', ' HALT-ALL', 'HALT']) {
      a.form.typed = bad
      expect(a.canSubmit.value, bad).toBe(false)
      await a.submit()
    }
    expect(calls).toHaveLength(0)
    a.form.typed = 'HALT-ALL'
    expect(a.canSubmit.value).toBe(true)
  })

  it('ref／reason／目标组的校验错误具名；有错就不能提交', async () => {
    const { action: a } = await setup()
    a.begin('haltInstrument')
    a.form.typed = a.confirmWord.value
    expect(a.errors.value).toMatchObject({ ref: 'required', reason: 'required', instrument: 'required' })
    a.form.ref = 'a\nb'
    a.form.reason = 'x'.repeat(129)
    a.form.group = 'x'
    expect(a.errors.value).toMatchObject({ ref: 'control', reason: 'too_long', group: 'invalid' })
    expect(a.canSubmit.value).toBe(false)
  })

  it('取消待办没有目标组与合约，只要 ref、reason 与意图号', async () => {
    const { action: a } = await setup()
    a.begin('cancelPending', { intentId: 'adm-1-g2' })
    expect(a.confirmWord.value).toBe('adm-1-g2')
    fill(a)
    expect(a.errors.value).toEqual({})
    expect(a.request.value?.path).toBe('/api/pri/v1/admin/pending/adm-1-g2')
  })
})

describe('useDangerousAction：键的生命周期', () => {
  it('成功：每次提交一个键，请求体与表单一致，结果全部确认并清掉未决记录', async () => {
    const { action: a, calls } = await setup()
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(calls).toEqual([{ key: 'key-1', body: { ref: 'INC-42', reason: '演练', group: 'all', scope: 'all', confirm: 'HALT-ALL' } }])
    expect(a.result.value?.ok).toBe(true)
    expect(a.finished.value).toBe(true)
    expect(useUnresolved().list.value).toHaveLength(0)
    // 已做完：同样内容不能再提交
    expect(a.canSubmit.value).toBe(false)
  })

  it('确定没发出的失败（3014）后重试：复用同一个键与同一请求体', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-3014' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('rate_limited')
    expect(a.form.typed).toBe('HALT-ALL') // 键入确认保留
    await a.submit()
    expect(calls.map((c) => c.key)).toEqual(['key-1', 'key-1'])
    expect(calls[1]?.body).toEqual(calls[0]?.body)
    expect(useUnresolved().list.value).toHaveLength(0) // 确定没发出，不留未决
  })

  it('改了任何字段：换新键、清掉键入确认、旧结果作废，必须重走确认', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-3014' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    a.form.reason = '改了原因'
    await nextTick()
    expect(a.form.typed).toBe('')
    expect(a.result.value).toBeNull()
    expect(a.canSubmit.value).toBe(false)
    await a.submit() // 没重新确认：不发
    expect(calls).toHaveLength(1)
    a.form.typed = 'HALT-ALL'
    await a.submit()
    expect(calls.map((c) => c.key)).toEqual(['key-1', 'key-2'])
    expect(calls[1]?.body).toMatchObject({ reason: '改了原因' })
  })

  it('改了字段再改回去也要换新键（键跟请求体走，不跟「改没改过」走）', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-3014' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    a.form.ref = 'INC-43'
    await nextTick()
    a.form.ref = 'INC-42'
    await nextTick()
    a.form.typed = 'HALT-ALL'
    await a.submit()
    expect(calls.map((c) => c.key)).toEqual(['key-1', 'key-2'])
  })

  it('6002 同键异体：不保留键，下一次换新键并重走确认', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-6002' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('key_conflict')
    expect(a.info.value?.advice.newKey).toBe(true)
    expect(a.form.typed).toBe('') // 重走确认
    a.form.typed = 'HALT-ALL'
    await a.submit()
    expect(calls.map((c) => c.key)).toEqual(['key-1', 'key-2'])
  })

  it('单飞：提交中的重复点击一律忽略，只发一次', async () => {
    const { action: a, api, calls } = await setup()
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => (release = r))
    const first = api.tradingHalt
    api.tradingHalt = vi.fn(async (b, o) => {
      await gate
      return first(b, o)
    })
    a.begin('haltAll')
    fill(a)
    const p1 = a.submit()
    const p2 = a.submit()
    const p3 = a.submit()
    expect(a.submitting.value).toBe(true)
    expect(a.canSubmit.value).toBe(false)
    release()
    await Promise.all([p1, p2, p3])
    expect(api.tradingHalt).toHaveBeenCalledTimes(1)
    expect(calls).toHaveLength(1)
    expect(a.submitting.value).toBe(false)
  })

  it('没有乐观更新：请求在途时没有结果，也没有未决记录之外的任何状态变化', async () => {
    const { action: a, api } = await setup()
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => (release = r))
    const first = api.tradingHalt
    api.tradingHalt = vi.fn(async (b, o) => {
      await gate
      return first(b, o)
    })
    a.begin('haltAll')
    fill(a)
    const p = a.submit()
    await flushPromises()
    expect(a.result.value).toBeNull()
    release()
    await p
    expect(a.result.value).not.toBeNull()
  })
})

describe('useDangerousAction：结果未知后只能重放核对', () => {
  it('后端不可达：结果未知，写入未决记录；同一目标不得再提交（含改字段、重新开表单）', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('unreachable')
    expect(a.info.value?.effect).toBe('unknown')
    expect(a.locked.value).toBe(true)
    const stored = JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')
    expect(stored).toHaveLength(1)
    expect(stored[0]).toMatchObject({ key: 'key-1', operator: 'mock-emergency-stopper', check: 'replay', method: 'POST', path: '/api/pri/v1/admin/trading/halt' })

    // 同一表单里改字段、再键入确认：仍不能提交
    a.form.reason = '想换个说法再提交'
    a.form.typed = 'HALT-ALL'
    expect(a.canSubmit.value).toBe(false)
    await a.submit()
    // 开一个新表单、填同样内容：同样被挡住
    a.begin('haltAll')
    fill(a, { ref: 'INC-99', reason: '新表单' })
    expect(a.pendingRecord.value?.key).toBe('key-1')
    expect(a.canSubmit.value).toBe(false)
    await a.submit()
    expect(calls).toHaveLength(1)
  })

  it('用原键、原请求体重放：成功后清除未决记录，解除锁定', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    // 后台恢复（同一会话里换成正常的 api）
    const session = useSessionStore()
    history.replaceState({}, '', '/')
    const ok = createMockApi(() => session.loginName)
    setApi({ ...ok, tradingHalt: vi.fn(async (b, o) => (calls.push({ key: o.idempotencyKey, body: structuredClone(b) }), ok.tradingHalt(b, o))) })
    expect(a.canReplay.value).toBe(true)
    await a.replay()
    expect(calls).toHaveLength(2)
    expect(calls[1]?.key).toBe('key-1')
    expect(calls[1]?.body).toEqual(calls[0]?.body)
    expect(a.result.value?.ok).toBe(true)
    expect(useUnresolved().list.value).toHaveLength(0)
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toBeNull()
    expect(a.locked.value).toBe(false)
  })

  it('重放仍然未知：记录保留，继续锁着', async () => {
    const { action: a } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    await a.replay()
    expect(a.result.value?.ok).toBe(false)
    expect(useUnresolved().list.value).toHaveLength(1)
    expect(a.locked.value).toBe(true)
  })

  it('未决记录的操作员与当前 whoami 不一致：只展示，不允许重放（一次也不发）', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    // 换人登录：记录里是 mock-emergency-stopper，现在是 mock-resumer
    const session = useSessionStore()
    await session.logout()
    await session.login('mock:resumer', 'demo-password')
    resetUnresolved() // 刷新：内存丢失，记录从 sessionStorage 读回
    const b = useDangerousAction()
    b.begin('haltAll') // 同一目标：记录还在
    expect(b.pendingRecord.value?.operator).toBe('mock-emergency-stopper')
    expect(b.operatorMatches.value).toBe(false)
    expect(b.canReplay.value).toBe(false)
    await b.replay()
    expect(calls).toHaveLength(1)
    expect(useUnresolved().list.value).toHaveLength(1)
  })

  it('刷新后重放：记录从 sessionStorage 读回，同一操作员重新登录后可重放，键与体不变', async () => {
    const first = await setup({ scenario: 'write-down' })
    first.action.begin('haltAll')
    fill(first.action)
    await first.action.submit()
    // 刷新页面：内存里的记录丢失、会话丢失，存储还在；重新登录同一操作员
    resetUnresolved()
    const session = useSessionStore()
    await session.logout()
    history.replaceState({}, '', '/')
    const ok = createMockApi(() => session.loginName)
    const seen: { key: string; body: unknown }[] = []
    setApi({ ...ok, tradingHalt: vi.fn(async (b, o) => (seen.push({ key: o.idempotencyKey, body: structuredClone(b) }), ok.tradingHalt(b, o))) })
    await session.login('mock:emergency-stopper', 'demo-password')
    const b = useDangerousAction()
    b.begin('haltAll')
    expect(b.operatorMatches.value).toBe(true)
    expect(b.canReplay.value).toBe(true)
    await b.replay()
    expect(seen).toEqual([{ key: 'key-1', body: first.calls[0]?.body }])
    expect(b.result.value?.ok).toBe(true)
    expect(useUnresolved().list.value).toHaveLength(0)
  })

  it('审计降级：halt 照常放行，响应带 audit_degraded，页头横幅状态置位', async () => {
    const { action: a } = await setup({ scenario: 'write-audit-degraded' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.result.value?.ok).toBe(true)
    expect(a.auditDegraded.value).toBe(true)
    expect(a.finished.value).toBe(true)
  })

  it('审计降级：其他写＝确定未发出，用原键再试仍是未发出（确定没发出的重试不算重放）', async () => {
    const { action: a } = await setup({ scenario: 'write-audit-degraded' })
    a.begin('closeOnly', { instrument: 'BTC-PERP' })
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('audit_degraded')
    expect(a.info.value?.effect).toBe('not_sent')
    expect(a.auditDegraded.value).toBe(true)
    await a.submit()
    expect(a.info.value?.kind).toBe('audit_degraded') // 不是 audit_degraded_replay
    expect(a.locked.value).toBe(false)
    expect(useUnresolved().list.value).toHaveLength(0)
  })

  it('3014 重试后再遇审计降级：仍归为未发出，不标重放', async () => {
    const { action: a, session } = await setup({ scenario: 'write-3014' })
    a.begin('closeOnly', { instrument: 'BTC-PERP' })
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('rate_limited')
    history.replaceState({}, '', '/?scenario=write-audit-degraded')
    setApi(createMockApi(() => session.loginName))
    await a.submit()
    expect(a.info.value?.kind).toBe('audit_degraded')
  })

  it('结果未知后的重放遇审计降级：后端拒绝，原命令状态未知（重放才标 replay）', async () => {
    const { action: a, session } = await setup({ scenario: 'write-down' })
    a.begin('closeOnly', { instrument: 'BTC-PERP' })
    fill(a)
    await a.submit()
    expect(a.locked.value).toBe(true)
    history.replaceState({}, '', '/?scenario=write-audit-degraded')
    setApi(createMockApi(() => session.loginName))
    await a.replay()
    expect(a.info.value?.kind).toBe('audit_degraded_replay')
    expect(a.info.value?.effect).toBe('unknown')
    expect(a.locked.value).toBe(true)
  })
})

describe('useDangerousAction：部分生效与全不可达', () => {
  it('9006 部分 pending：不是全部确认；记录保留；逐组结果可见', async () => {
    const { action: a } = await setup({ scenario: 'write-partial' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('partial_pending')
    expect(a.info.value?.effect).toBe('partial')
    const res = a.result.value
    expect(res && !res.ok && res.rows.map((r) => r.outcome)).toEqual(['applied', 'pending'])
    expect(useUnresolved().list.value).toHaveLength(1)
    expect(a.locked.value).toBe(true)
  })

  it('9001 全不可达（逐组数组）：待生效；不引导换新键；记录保留', async () => {
    const { action: a } = await setup({ scenario: 'write-unreachable-all' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('all_unreachable')
    expect(a.info.value?.effect).toBe('pending')
    expect(a.info.value?.advice.newKey).toBe(false)
    expect(useUnresolved().list.value).toHaveLength(1)
  })

  it('全部失败（9006 全 failed）是确定的终态：清除记录，不锁', async () => {
    const { action: a } = await setup({ scenario: 'write-failed' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(useUnresolved().list.value).toHaveLength(0)
    expect(a.locked.value).toBe(false)
  })
})

describe('useDangerousAction：9006 混合结果（有 applied、无 pending）', () => {
  it('终局：不能再提交，键与确认不清，记录已清；不会用新键重发', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-mixed' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    const res = a.result.value
    expect(res && !res.ok && res.rows.map((r) => r.outcome)).toEqual(['applied', 'failed'])
    expect(a.finished.value).toBe(true)
    expect(a.canSubmit.value).toBe(false)
    await a.submit()
    expect(calls).toHaveLength(1)
    expect(useUnresolved().list.value).toHaveLength(0)
  })

  it('全部 failed 仍可重试（对照）：未锁定、可再提交', async () => {
    const { action: a } = await setup({ scenario: 'write-failed' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(a.finished.value).toBe(false)
    a.form.typed = a.confirmWord.value
    expect(a.canSubmit.value).toBe(true)
  })
})

describe('useDangerousAction：回读核对', () => {
  it('没有 audit.read：审计读口不可用，标注并且不发请求', async () => {
    const { action: a, api } = await setup({ scenario: 'write-partial' })
    const spy = vi.spyOn(api, 'intents')
    a.begin('haltAll')
    fill(a)
    await a.submit()
    await a.readBack()
    expect(a.readback.unavailable).toBe(true)
    expect(spy).not.toHaveBeenCalled()
  })

  it('持 audit.read：按幂等键回读，终态与 late 也读得到', async () => {
    const { action: a, api } = await setup({ scenario: 'write-partial', token: 'mock:emergency-stopper,auditor' })
    const spy = vi.spyOn(api, 'intents')
    a.begin('haltAll')
    fill(a)
    await a.submit()
    await a.readBack()
    expect(spy).toHaveBeenCalledWith({ idempotency_key: 'key-1' })
    expect(a.readback.status).toBe('ok')
    expect(a.readback.rows.map((r) => r.outcome)).toEqual(['applied', 'pending'])
  })

  it('成功后按派生请求号回读', async () => {
    const { action: a, api } = await setup({ token: 'mock:emergency-stopper,auditor' })
    const spy = vi.spyOn(api, 'intents')
    a.begin('haltAll')
    fill(a)
    await a.submit()
    await a.readBack()
    const arg = spy.mock.calls[0]?.[0]
    expect(arg?.derived_request_id).toMatch(/^adm-/)
    expect(arg?.idempotency_key).toBeUndefined()
  })
})

describe('useDangerousAction：发送前先写「已发出」记录（B1）', () => {
  function hang(api: AdminApi) {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => (release = r))
    const first = api.tradingHalt
    api.tradingHalt = vi.fn(async (b, o) => {
      await gate
      return first(b, o)
    })
    return release
  }

  it('响应挂起时记录已在 sessionStorage 里；同目标 locked，不能换新键重提', async () => {
    const { action: a, api, calls } = await setup()
    const release = hang(api)
    a.begin('haltAll')
    fill(a)
    const p = a.submit()
    await flushPromises()
    const stored = JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')
    expect(stored).toHaveLength(1)
    expect(stored[0]).toMatchObject({ key: 'key-1', operator: 'mock-emergency-stopper', check: 'replay', body: { scope: 'all', confirm: 'HALT-ALL' } })
    expect(a.locked.value).toBe(true)
    // 「刷新」：另起一个表单（新 hook），同一目标被挡住，不能换新键
    const b = useDangerousAction({ newKey: () => 'key-X' })
    b.begin('haltAll')
    fill(b, { ref: 'INC-99' })
    expect(b.pendingRecord.value?.key).toBe('key-1')
    expect(b.canSubmit.value).toBe(false)
    await b.submit()
    expect(calls).toHaveLength(0)
    release()
    await p
    expect(calls.map((c) => c.key)).toEqual(['key-1'])
    expect(useUnresolved().list.value).toHaveLength(0) // 成功后清除
  })

  it('刷新后：记录来自存储，同一操作员重放核对，键与体不变', async () => {
    const { action: a, api } = await setup()
    hang(api) // 永不放行：相当于刷新时请求仍挂着
    a.begin('haltAll')
    fill(a)
    void a.submit()
    await flushPromises()
    resetUnresolved()
    const session = useSessionStore()
    const ok = createMockApi(() => session.loginName)
    const seen: string[] = []
    setApi({ ...ok, tradingHalt: vi.fn(async (b2, o) => (seen.push(o.idempotencyKey), ok.tradingHalt(b2, o))) })
    const b = useDangerousAction()
    b.begin('haltAll')
    expect(b.canReplay.value).toBe(true)
    await b.replay()
    expect(seen).toEqual(['key-1'])
    expect(useUnresolved().list.value).toHaveLength(0)
  })

  it('客户端超时：按结果未知处理并保留记录，不自动重发', async () => {
    const { api } = await setup()
    api.tradingHalt = vi.fn((_b, o) => new Promise<never>((_res, rej) => o.signal?.addEventListener('abort', () => rej(new DOMException('aborted', 'AbortError')))))
    let n = 0
    const a = useDangerousAction({ newKey: () => `t-${++n}`, timeoutMs: 20 })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    expect(api.tradingHalt).toHaveBeenCalledTimes(1)
    expect(a.info.value?.kind).toBe('aborted')
    expect(a.info.value?.effect).toBe('unknown')
    expect(a.locked.value).toBe(true)
    expect(useUnresolved().list.value).toHaveLength(1)
  })
})

describe('useDangerousAction：未决锁的范围（停止类带组号）', () => {
  it('组 1 的未决不挡组 2 与 all 的暂停；同组仍被挡；恢复与暂停互不挡', async () => {
    const { action: a } = await setup({ scenario: 'write-unreachable-all' })
    a.begin('haltAll', { group: '1' })
    fill(a)
    await a.submit()
    expect(a.locked.value).toBe(true)
    for (const group of ['2', 'all']) {
      a.begin('haltAll', { group })
      expect(a.pendingRecord.value, group).toBeUndefined()
      expect(a.locked.value, group).toBe(false)
    }
    a.begin('haltAll', { group: '1' })
    expect(a.locked.value).toBe(true)
    // 方向相反的恢复不被暂停的未决挡住
    a.begin('resumeAll', { group: '1' })
    expect(a.locked.value).toBe(false)
  })

  it('单合约暂停与 close-only 同样带组号；恢复类与受理开关保持保守（不带组号）', async () => {
    const f = { ref: 'r', reason: 'x', instrument: 'BTC-PERP', intentId: '' }
    const t = (id: keyof typeof ACTIONS, group: string) => ACTIONS[id].target({ ...f, group })
    expect(t('haltInstrument', '1')).not.toBe(t('haltInstrument', '2'))
    expect(t('closeOnly', '1')).not.toBe(t('closeOnly', '2'))
    expect(t('resumeAll', '1')).toBe(t('resumeAll', '2'))
    expect(t('resumeInstrument', '1')).toBe(t('resumeInstrument', '2'))
    expect(t('serviceClose', '1')).toBe(t('serviceClose', '2'))
    expect(t('serviceOpen', '1')).toBe(t('serviceOpen', '2'))
  })
})

describe('useDangerousAction：记录完整性与操作员为空', () => {
  it('sessionStorage 里的体被改动：拒绝重放，一次也不发', async () => {
    const { action: a, calls } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    const stored = JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')
    stored[0].body.reason = '被人改过'
    sessionStorage.setItem(UNRESOLVED_KEY, JSON.stringify(stored))
    resetUnresolved()
    const b = useDangerousAction()
    b.begin('haltAll')
    expect(b.intact.value).toBe(false)
    expect(b.canReplay.value).toBe(false)
    await b.replay()
    expect(calls).toHaveLength(1)
  })

  it('空操作员名不得通过比对：记录名为空、或 whoami 名为空，都不允许重放', async () => {
    expect(sameOperator('', '')).toBe(false)
    expect(sameOperator('', 'op')).toBe(false)
    expect(sameOperator('op', '')).toBe(false)
    expect(sameOperator('op', undefined)).toBe(false)
    expect(sameOperator('op', 'op')).toBe(true)
    const { action: a, session } = await setup({ scenario: 'write-down' })
    a.begin('haltAll')
    fill(a)
    await a.submit()
    // whoami 名字被清空
    session.whoami = { ...(session.whoami as NonNullable<typeof session.whoami>), operator: '' }
    expect(a.operatorMatches.value).toBe(false)
    expect(a.canReplay.value).toBe(false)
  })
})

describe('useDangerousAction：状态／处置请求的 version 取提交时刻', () => {
  async function setupAccount(scenario?: string) {
    const s = await setup({ scenario, token: 'mock:account-admin' })
    const sent: { key: string; version: unknown }[] = []
    const base = s.api
    setApi({
      ...base,
      accountStatus: vi.fn(async (acc, b, o) => {
        sent.push({ key: o.idempotencyKey, version: b.version })
        return base.accountStatus(acc, b, o)
      }),
    })
    const clock = { t: 1000 }
    let n = 0
    const action = useDangerousAction({ newKey: () => `key-${++n}`, now: () => clock.t })
    return { action, clock, sent }
  }
  const fillStatus = (a: ReturnType<typeof useDangerousAction>) => {
    a.form.account = '9001'
    a.form.group = '1'
    a.form.flags = ['no-trade']
    a.form.ref = 'CHG-1'
    a.form.reason = 'x'
    a.form.typed = '9001'
  }

  it('打开表单时与提交时时钟不同：发出的 version 等于提交时的值', async () => {
    const { action: a, clock, sent } = await setupAccount()
    a.begin('setAccountStatus')
    expect(a.form.version).toBe('1000')
    clock.t = 2000
    fillStatus(a)
    await a.submit()
    expect(sent).toEqual([{ key: 'key-1', version: '2000' }])
  })

  it('6006 之后重新提交：version 变新、键变新', async () => {
    const { action: a, clock, sent } = await setupAccount('write-6006')
    a.begin('setAccountStatus')
    clock.t = 2000
    fillStatus(a)
    await a.submit()
    expect(a.info.value?.kind).toBe('stale_version')
    clock.t = 3000
    a.form.typed = '9001' // 6006 清了键入确认，重新确认
    await a.submit()
    expect(sent).toEqual([
      { key: 'key-1', version: '2000' },
      { key: 'key-2', version: '3000' },
    ])
  })
})

describe('useDangerousAction：下游认证拒绝（终局）后重开对话框换新键', () => {
  it('等级固定被拒 unauthorized：同一键会一直被拒，关闭重开后用新键重新发起', async () => {
    const { session, api } = await setup({ token: 'mock:tier-pinner' })
    const keys: string[] = []
    setApi({
      ...api,
      pinAccountTier: vi.fn(async (_a, _b, o) => {
        keys.push(o.idempotencyKey)
        throw new ApiError({ status: 409, errCode: 6006, errMsg: 'refused', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'r', data: [{ name: 'reason', value: 'unauthorized' }] })
      }),
    })
    void session
    let n = 0
    const a = useDangerousAction({ newKey: () => `tk-${++n}` })
    for (let i = 0; i < 2; i++) {
      a.begin('pinTier', { account: '9002', payload: { tier: '5' } })
      fill(a)
      await a.submit()
      expect(a.info.value?.kind).toBe('tier_refused')
      expect(a.info.value?.closeData?.['reason']).toBe('unauthorized')
      a.close()
    }
    expect(keys).toEqual(['tk-1', 'tk-2'])
  })
})
