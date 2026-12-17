import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ApiError, UnreachableError, type AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { createMockMarketApi, MOCK_INSTRUMENTS } from '../../api/mock/market.ts'
import {
  stateAuditDegraded,
  stateGroupUnreachable,
  stateNormal,
  statePlatformHalt,
  stateWithLate,
  stateWithPending,
} from '../../api/mock/fixtures.ts'
import type { StateResponse } from '../../api/types.ts'
import { baseApi, mountApp } from '../../test-utils.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
})

const TOKEN = 'mock:resumer'
type StateFn = () => Promise<StateResponse>
function apiWith(state: StateFn): AdminApi {
  return { ...baseApi, whoami: createMockApi(() => TOKEN).whoami, state }
}
const fixed = (s: StateResponse): StateFn => async () => structuredClone(s)

async function mountWith(state: StateFn) {
  const m = await mountApp('/', { token: TOKEN, api: apiWith(state) })
  await flushPromises()
  return m
}
const q = (w: Awaited<ReturnType<typeof mountWith>>['wrapper'], id: string) => w.find(`[data-testid="${id}"]`)

describe('总览页', () => {
  it('正常：平台状态一句话、两张组卡、state 原样、无告警', async () => {
    const { wrapper: w } = await mountWith(fixed(stateNormal))
    expect(q(w, 'platform-status').text()).toContain('2 / 2 个风控组就绪')
    expect(q(w, 'platform-status').text()).toContain('全平台未停止新委托')
    for (const g of ['1', '2']) {
      const c = q(w, `group-card-${g}`)
      expect(c.text()).toContain(`风控组 ${g}`)
      expect(c.text()).toContain('就绪')
      expect(c.find('[data-testid="field-state"]').text()).toBe('open')
    }
    expect(q(w, 'late-alert').exists()).toBe(false)
    expect(q(w, 'audit-degraded-banner').exists()).toBe(false)
    expect(q(w, 'overview-content').attributes('data-stale')).toBe('false')
    expect(q(w, 'health-matrix-empty').exists()).toBe(true)
    expect(q(w, 'pending-table').text()).toContain('没有待办意图')
  })

  it('关键指标卡：风控组就绪 N/M、待办意图数、迟到结果；24 小时成交额卡独立于 state', async () => {
    const { wrapper: w } = await mountWith(fixed(stateNormal))
    expect(q(w, 'kpi-ready').text()).toContain('2/ 2')
    expect(q(w, 'kpi-ready').text()).toContain('全部就绪')
    expect(q(w, 'kpi-pending').text()).toContain('没有待办意图')
    expect(q(w, 'kpi-late').attributes('data-bad')).toBe('false')
    expect(q(w, 'kpi-late').text()).toContain('没有迟到结果')
    expect(w.findAll('[data-testid^="kpi-"]').filter((e) => e.attributes('data-testid') !== 'kpi-row')).toHaveLength(4) // 三张 state 卡 + 独立的成交额卡
    expect(q(w, 'kpi-row').find('[data-testid="kpi-volume"]').exists()).toBe(false) // 成交额卡不在 state 的指标行里
  })

  it('迟到时迟到结果卡整卡变红并带文字；待办数与等待重发数按 state 数', async () => {
    const { wrapper: w } = await mountWith(fixed(stateWithLate))
    const k = q(w, 'kpi-late')
    expect(k.attributes('data-bad')).toBe('true')
    expect(k.classes()).toContain('bad')
    expect(k.text()).toContain('需人工核对')
    expect(k.find('svg').attributes('aria-hidden')).toBe('true')
    expect(q(w, 'kpi-pending').text()).toContain('2')
    expect(q(w, 'kpi-pending').text()).toContain('其中 1 条等待重发')
  })

  it('未就绪时指标卡写「有组未就绪」，读不到的组数单列', async () => {
    const { wrapper: w } = await mountWith(fixed(stateGroupUnreachable))
    expect(q(w, 'kpi-ready').text()).toContain('1/ 2')
    expect(q(w, 'kpi-ready').text()).toContain('有组未就绪')
    expect(q(w, 'kpi-ready').text()).toContain('1 个风控组读不到')
  })

  it('风控组落后量：日志末尾减已应用，大数精确；读不到显示「—」', async () => {
    const s = structuredClone(stateNormal)
    s.groups[0] = { group: '1', status: 'ok', ready: true, applied_seq: '18446744073709551610', journal_end: '18446744073709551615' }
    s.groups[1] = { group: '2', status: 'ok', ready: true, applied_seq: '8811990' }
    const { wrapper: w } = await mountWith(fixed(s))
    expect(q(w, 'group-card-1').find('[data-testid="lag-value"]').text()).toBe('落后 5')
    expect(q(w, 'group-card-1').find('.bar i').classes()).toContain('w')
    expect(q(w, 'group-card-2').find('[data-testid="lag-value"]').text()).toBe('落后 —')
    expect(q(w, 'group-card-2').find('.bar').exists()).toBe(false) // 读不到不画进度条
    const full = await mountWith(fixed(stateNormal))
    expect(q(full.wrapper, 'group-card-1').find('[data-testid="lag-value"]').text()).toBe('落后 0')
    expect(q(full.wrapper, 'group-card-1').find('.bar i').attributes('style')).toContain('width: 100%')
  })

  it('站点矩阵保留同一站点的每个成员及探测状态', async () => {
    const stamp = '2026-11-20T00:00:00Z'
    const api = { ...apiWith(fixed(stateNormal)), listSubsystems: async () => ({ subsystems: [
      { id: 'matcherd', name: '撮合', configured: true, state: 'readonly' as const, health: { status: 'degraded' as const, reasons: [], checked_at: stamp, members: [
        { source: 'leader', site: 'east', status: 'ok', checked_at: stamp },
        { source: 'follower', site: 'east', status: 'down', checked_at: stamp },
        { source: 'second', site: 'west', status: 'unknown', probe_error: 'timeout', checked_at: stamp },
      ] } },
    ] }) }
    const { wrapper } = await mountApp('/', { token: TOKEN, api })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="site-matrix"]').exists()).toBe(true))
    const matrix = wrapper.get('[data-testid="site-matrix"]')
    expect(matrix.text()).toContain('east')
    expect(matrix.text()).toContain('west')
    expect(matrix.findAll('time')).toHaveLength(3)
    expect(matrix.text()).toContain('leader')
    expect(matrix.text()).toContain('follower')
    wrapper.unmount()
  })

  it('迟到行整行标红（data-tone=bad），非迟到行没有', async () => {
    const { wrapper: w } = await mountWith(fixed(stateWithLate))
    const rows = q(w, 'pending-table').findAll('tbody tr')
    expect(rows).toHaveLength(2)
    expect(rows[0]?.attributes('data-tone')).toBe('bad')
    expect(rows[1]?.attributes('data-tone')).toBeUndefined()
  })

  it('数据陈旧时副标题的结论也灰显并对读屏隐藏', async () => {
    let fail = false
    const f = async () => {
      if (fail) throw new UnreachableError()
      return structuredClone(stateNormal)
    }
    const { wrapper: w } = await mountWith(f)
    expect(q(w, 'platform-status').attributes('aria-hidden')).toBeUndefined()
    fail = true
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'platform-status').attributes('aria-hidden')).toBe('true')
    expect(q(w, 'platform-status').classes()).toContain('stale-text')
  })

  it('数据陈旧时审计降级横幅也灰显并对读屏隐藏', async () => {
    let fail = false
    const f = async () => {
      if (fail) throw new UnreachableError()
      return structuredClone(stateAuditDegraded)
    }
    const { wrapper: w } = await mountWith(f)
    expect(q(w, 'audit-degraded-banner').attributes('aria-hidden')).toBeUndefined()
    fail = true
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'audit-degraded-banner').attributes('aria-hidden')).toBe('true')
    expect(q(w, 'audit-degraded-banner').classes()).toContain('stale-text')
  })

  it('含 pending：表格列齐全，序号、编号原样（字符串不经 Number）', async () => {
    const { wrapper: w } = await mountWith(fixed(stateWithPending))
    const t = q(w, 'pending-table').text()
    for (const c of ['意图编号', '组', '种类', '资源', '操作员', '引用', '状态', '尝试', '最近错误', '下次重发', '登记时刻']) expect(t).toContain(c)
    expect(t).toContain('9000000000000000101') // 超过 2^53，经 Number 会变形
    expect(t).toContain('trading:platform')
    expect(t).toContain('timeout')
    expect(q(w, 'late-alert').exists()).toBe(false)
  })

  it('含 late：单独红色告警（role=alert），行内标记；无 late 的意图不进告警', async () => {
    const { wrapper: w } = await mountWith(fixed(stateWithLate))
    const a = q(w, 'late-alert')
    expect(a.exists()).toBe(true)
    expect(a.attributes('role')).toBe('alert')
    expect(a.text()).toContain('1 条意图有迟到结果')
    expect(a.text()).toContain('9000000000000000099')
    expect(a.text()).not.toContain('9000000000000000101')
    expect(q(w, 'late-9000000000000000099').text()).toContain('late_applied')
    expect(q(w, 'late-9000000000000000101').exists()).toBe(false)
  })

  it('audit_degraded：页头红色横幅，写明写操作被拒、trading.halt 仍放行', async () => {
    const { wrapper: w } = await mountWith(fixed(stateAuditDegraded))
    const b = q(w, 'audit-degraded-banner')
    expect(b.attributes('role')).toBe('alert')
    expect(b.text()).toContain('写操作被拒绝')
    expect(b.text()).toContain('trading.halt 仍然放行')
  })

  it('某组 unreachable：用不可达态，不显示就绪，也不显示其余字段', async () => {
    const { wrapper: w } = await mountWith(fixed(stateGroupUnreachable))
    const c = q(w, 'group-card-2')
    expect(c.find('[data-status="unreachable"]').exists()).toBe(true)
    expect(c.text()).toContain('不可达')
    expect(c.text()).not.toContain('就绪')
    expect(c.find('[data-testid="field-state"]').exists()).toBe(false)
    expect(q(w, 'group-card-1').text()).toContain('就绪')
    expect(q(w, 'platform-status').text()).toContain('1 / 2 个风控组就绪')
    expect(q(w, 'platform-status').text()).toContain('1 个风控组读不到')
    // 有组读不到时不得写「未停止」：只能说无法确认
    expect(q(w, 'platform-status').text()).not.toContain('未停止新委托')
    expect(q(w, 'halt-none').exists()).toBe(false)
    expect(q(w, 'halt-unknown').text()).toContain('无法确认是否停止')
  })

  it('ok 但 ready=false 的组（可能漏报停止）：不写「未停止」，只写无法确认，n 含未就绪组', async () => {
    const s = structuredClone(stateNormal) // 两组都没有 trading_halt 字段
    s.groups[0] = { group: '1', status: 'ok', ready: false, state: 'recovering' }
    const { wrapper: w } = await mountWith(fixed(s))
    expect(q(w, 'platform-status').text()).not.toContain('未停止新委托')
    expect(q(w, 'halt-none').exists()).toBe(false)
    expect(q(w, 'halt-unknown').text()).toContain('有 1 个组读不到或未就绪，无法确认是否停止')
  })

  it('一个读不到、一个未就绪：n 为 2', async () => {
    const s = structuredClone(stateNormal)
    s.groups[0] = { group: '1', status: 'ok', ready: false }
    s.groups[1] = { group: '2', status: 'unreachable' }
    const { wrapper: w } = await mountWith(fixed(s))
    expect(q(w, 'halt-unknown').text()).toContain('有 2 个组')
  })

  it('全部组都读得到且没有停止信息：才写「全平台未停止新委托」', async () => {
    const { wrapper: w } = await mountWith(fixed(stateNormal))
    expect(q(w, 'halt-none').text()).toContain('全平台未停止新委托')
    expect(q(w, 'halt-unknown').exists()).toBe(false)
  })

  it('暂停详情用风控组的数量和限制对象，只用公开合约目录解析名称', async () => {
    const state = structuredClone(stateNormal)
    const group = state.groups[0]!
    group.trading_halt = { platform: false, count: '1', instruments: ['3'], overflow: false, gen: '1', by: 'riskd-instrument', ref: 'instrument_listed', scope: '3' }
    const instruments = vi.fn(async () => MOCK_INSTRUMENTS.map((row) => row.instrument === 3 ? { ...row, symbol: 'BTCT_USDT' } : row))
    const { wrapper } = await mountApp('/', {
      token: TOKEN, api: apiWith(fixed(state)), market: { ...createMockMarketApi(null), instruments },
    })
    await vi.waitFor(() => expect(q(wrapper, 'halt-1').exists()).toBe(true))
    const halt = q(wrapper, 'halt-1').text()
    expect(halt).toContain('已暂停 1 个合约 · BTCT_USDT')
    expect(halt).toContain('最近限制对象：BTCT_USDT')
    expect(halt).toContain('交易限制版本：1')
    expect(halt).toContain('instrument_listed')
    expect(instruments).toHaveBeenCalledTimes(1)
  })

  it('暂停状态保留风控计数和省略提示，目录不可用时显示合约 ID', async () => {
    const state = structuredClone(stateNormal)
    const group = state.groups[0]!
    group.trading_halt = { platform: false, count: '17', instruments: ['3'], overflow: true, gen: '9', scope: '1' }
    const { wrapper } = await mountApp('/', {
      token: TOKEN, api: apiWith(fixed(state)), market: { ...createMockMarketApi(null), instruments: async () => { throw new UnreachableError() } },
    })
    await vi.waitFor(() => expect(q(wrapper, 'halt-1').exists()).toBe(true))
    const halt = q(wrapper, 'halt-1').text()
    expect(halt).toContain('已暂停 17 个合约 · 合约 ID 3')
    expect(halt).toContain('最近限制对象：合约 ID 1')
    expect(halt).toContain('交易限制版本：9')
    expect(halt).toContain('（列表已截断）')
  })

  it('平台级停止与等待标记价：字符串原样显示', async () => {
    const { wrapper: w } = await mountWith(fixed(statePlatformHalt))
    expect(q(w, 'platform-status').text()).toContain('有平台级停止')
    expect(q(w, 'halt-1').text()).toContain('平台级：是')
    expect(q(w, 'halt-1').text()).toContain('最近限制对象：全平台')
    expect(q(w, 'halt-1').text()).toContain('INC-40')
    expect(q(w, 'paused-2').text()).toContain('1, 2')
    expect(q(w, 'group-card-1').find('[data-testid="field-state"]').text()).toBe('halted')
  })

  it('未就绪的组显示「未就绪」而不是就绪', async () => {
    const s = structuredClone(stateNormal)
    s.groups[0] = { group: '1', status: 'ok', ready: false, state: 'recovering', reason: 'catching_up' }
    const { wrapper: w } = await mountWith(fixed(s))
    expect(q(w, 'group-card-1').text()).toContain('未就绪')
    expect(q(w, 'group-card-1').text()).toContain('catching_up')
  })

  it('加载：Skeleton；返回后换成内容', async () => {
    let done: (s: StateResponse) => void = () => undefined
    const { wrapper: w } = await mountWith(() => new Promise<StateResponse>((r) => (done = r)))
    expect(q(w, 'overview-loading').exists()).toBe(true)
    expect(q(w, 'overview-content').exists()).toBe(false)
    done(structuredClone(stateNormal))
    await flushPromises()
    expect(q(w, 'overview-loading').exists()).toBe(false)
    expect(q(w, 'group-card-1').exists()).toBe(true)
  })

  it('空（没有任何风控组）：尚无数据＋重试', async () => {
    const { wrapper: w } = await mountWith(fixed({ audit_degraded: false, groups: [], pending: [] }))
    expect(q(w, 'overview-empty').text()).toContain('尚无数据')
    expect(q(w, 'overview-empty').find('button').exists()).toBe(true)
  })

  it('错误（从未成功）：错误卡＋原因＋重试，重试成功后恢复', async () => {
    let fail = true
    const f = vi.fn(async () => {
      if (fail) throw new UnreachableError()
      return structuredClone(stateNormal)
    })
    const { wrapper: w } = await mountWith(f)
    expect(q(w, 'overview-error').text()).toContain('取不到平台状态')
    expect(q(w, 'overview-error').text()).toContain('后台不可达')
    expect(q(w, 'group-card-1').exists()).toBe(false)
    fail = false
    await q(w, 'overview-error').find('button').trigger('click')
    await flushPromises()
    expect(q(w, 'overview-error').exists()).toBe(false)
    expect(q(w, 'group-card-1').exists()).toBe(true)
  })

  it('2014：说明无权限', async () => {
    const { wrapper: w } = await mountWith(async () => {
      throw new ApiError({ status: 403, errCode: 2014, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: 'r' })
    })
    expect(q(w, 'overview-error').text()).toContain('没有读取平台状态的权限')
  })

  it('刷新失败：保留旧数据但灰显，标「上次成功时间＋原因」；成功后恢复', async () => {
    let fail = false
    const f = async () => {
      if (fail) throw new UnreachableError()
      return structuredClone(stateNormal)
    }
    const { wrapper: w } = await mountWith(f)
    expect(q(w, 'overview-content').attributes('data-stale')).toBe('false')
    const ok = q(w, 'refresh-last').text()
    expect(ok).toMatch(/上次成功 \d{2}:\d{2}:\d{2}/)
    fail = true
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'overview-content').attributes('data-stale')).toBe('true')
    expect(q(w, 'overview-content').classes()).toContain('stale')
    expect(q(w, 'stale-note').exists()).toBe(true)
    expect(q(w, 'overview-inner').attributes('aria-hidden')).toBe('true') // 旧内容里的「就绪」不让读屏器读
    expect(q(w, 'group-card-1').exists()).toBe(true) // 旧数据还在
    expect(q(w, 'refresh-last').text()).toBe(ok) // 仍是上次成功的时间
    expect(q(w, 'refresh-error').text()).toContain('原因：后台不可达')
    expect(q(w, 'refresh-status').text()).toBe('失败')
    expect(q(w, 'global-status').text()).toContain('与后台失联')
    expect(q(w, 'global-status').text()).not.toContain('就绪')
    fail = false
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'overview-content').attributes('data-stale')).toBe('false')
    expect(q(w, 'overview-inner').attributes('aria-hidden')).toBeUndefined()
    expect(q(w, 'refresh-error').exists()).toBe(false)
    expect(q(w, 'refresh-status').text()).toBe('正常')
  })

  it('RefreshControl：暂停／恢复、改间隔', async () => {
    const f = vi.fn(async () => structuredClone(stateNormal))
    const { wrapper: w } = await mountWith(f)
    await q(w, 'refresh-pause').trigger('click')
    expect(q(w, 'refresh-status').text()).toBe('已暂停')
    expect(q(w, 'refresh-pause').text()).toBe('恢复')
    await q(w, 'refresh-pause').trigger('click')
    await flushPromises()
    expect(q(w, 'refresh-status').text()).toBe('正常')
    await q(w, 'refresh-interval').find('select').setValue('30000')
    expect(JSON.parse(localStorage.getItem('admin-web.refresh.state') ?? '{}').intervalMs).toBe(30000)
  })

  it('离开总览不停全局状态条的订阅；退出登录后订阅全部释放（无定时器、再久也不再请求）', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const f = vi.fn(async () => structuredClone(stateNormal))
    const { wrapper: w, router, session } = await mountWith(f)
    await vi.advanceTimersByTimeAsync(0) // 首次取数的 0ms 定时器
    await router.push('/trading')
    await flushPromises()
    expect(w.find('[data-testid="global-status"]').text()).toContain('风控组 2/2 就绪')
    const before = f.mock.calls.length
    await vi.advanceTimersByTimeAsync(10_000) // 一个默认间隔：状态条订阅仍在跑
    expect(f.mock.calls.length).toBe(before + 1)
    await session.logout()
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    await flushPromises()
    expect(vi.getTimerCount()).toBe(0)
    const calls = f.mock.calls.length
    await vi.advanceTimersByTimeAsync(120_000)
    expect(f.mock.calls.length).toBe(calls)
  })
})
