import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ApiError, UnreachableError, type AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { stateGroupUnreachable, stateNormal } from '../../api/mock/fixtures.ts'
import type { MarketApi } from '../../api/market.ts'
import { createMockMarketApi } from '../../api/mock/market.ts'
import type { StateResponse } from '../../api/types.ts'
import { baseApi, mountApp } from '../../test-utils.ts'
import { groupHealth } from './subsystemModel.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
})

const TOKEN = 'mock:risk-reader'
const apiWith = (state: () => Promise<StateResponse>): AdminApi => {
  const m = createMockApi(() => TOKEN)
  return { ...baseApi, whoami: m.whoami, state, listSubsystems: m.listSubsystems }
}
async function open(state: () => Promise<StateResponse>, market: MarketApi = createMockMarketApi(null)) {
  const m = await mountApp('/subsystems', { token: TOKEN, api: apiWith(state), market })
  await vi.waitFor(() => expect(m.wrapper.find('[data-testid="subsystems-loading"]').exists()).toBe(false))
  await flushPromises()
  return m
}
const fixed = (s: StateResponse) => async () => structuredClone(s)

describe('groupHealth', () => {
  it('不可达／就绪／未就绪', () => {
    expect(groupHealth({ group: '1', status: 'unreachable' })).toBe('unreachable')
    expect(groupHealth({ group: '1', status: 'ok', ready: true })).toBe('ready')
    expect(groupHealth({ group: '1', status: 'ok', ready: false })).toBe('notReady')
    expect(groupHealth({ group: '1', status: 'ok' })).toBe('notReady')
  })
})

describe('子系统状态页', () => {
  it('主路径：风控组卡片与明细表、未接入的子系统明说', async () => {
    const { wrapper: w } = await open(fixed(stateNormal))
    expect(w.find('[data-testid="subsystems-page"]').exists()).toBe(true)
    expect(w.find('[data-testid="sub-card-group-1"]').attributes('data-health')).toBe('ready')
    expect(w.find('[data-testid="sub-card-group-1"]').text()).toContain('就绪')
    expect(w.find('[data-testid="subsystems-risk-table"]').text()).toContain('8,812,001')
    // 撮合集群在表里是只读项：显示健康（两个成员），不再是「需走定序路径」占位
    expect(w.find('[data-testid="sub-card-matcher"]').attributes('data-health')).toBe('notReady')
    expect(w.find('[data-testid="ctl-readonly-matcherd"]').text()).toContain('只读（复制状态，控制需走定序）')
    expect(w.find('[data-testid="replicated-risk"]').text()).toContain('暂不支持')
    expect(w.find('[data-testid="ctl-pause-matcherd"]').exists()).toBe(false)
    expect(w.find('[data-testid="sub-card-market"]').attributes('data-health')).toBe('ready')
    expect(w.find('[data-testid="placeholder-page"]').exists()).toBe(false)
  })

  it('不可达的组：具名状态，不显示 0 冒充', async () => {
    const { wrapper: w } = await open(fixed(stateGroupUnreachable))
    const un = w.findAll('[data-health="unreachable"]')
    expect(un.length).toBeGreaterThan(0)
    expect(un[0]?.text()).toContain('不可达')
    expect(un[0]?.text()).toContain('读不到该组')
  })

  it('状态过滤：只看不可达／未接入／未就绪', async () => {
    const { wrapper: w } = await open(fixed(stateGroupUnreachable))
    await w.find('[data-testid="subsystems-filter"] select').setValue('notWired')
    expect(w.find('[data-testid="sub-card-relay"]').exists()).toBe(true)
    expect(w.find('[data-testid="sub-card-group-1"]').exists()).toBe(false)
    await w.find('[data-testid="subsystems-filter"] select').setValue('ready')
    expect(w.find('[data-testid="sub-card-relay"]').exists()).toBe(false)
    await w.find('[data-testid="subsystems-filter"] select').setValue('notReady')
    expect(w.find('[data-testid="sub-card-matcher"]').exists()).toBe(true) // 撮合集群只读项：降级＝未就绪
  })

  it('行情下线：行情卡具名降级', async () => {
    const market: MarketApi = {
      ...createMockMarketApi(null),
      ticker: async () => {
        throw new ApiError({ status: 503, errCode: 9001, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: '1000', requestId: 'r' })
      },
    }
    const { wrapper: w } = await open(fixed(stateNormal), market)
    await vi.waitFor(() => expect(w.find('[data-testid="sub-card-market"]').attributes('data-health')).toBe('notReady'))
    expect(w.find('[data-testid="sub-card-market"]').text()).toContain('未部署')
  })

  it('出错：state 读不到时显示错误态与重试', async () => {
    const { wrapper: w } = await open(async () => {
      throw new UnreachableError()
    })
    expect(w.find('[data-testid="subsystems-error"]').exists()).toBe(true)
    expect(w.find('[data-testid="subsystems-content"]').exists()).toBe(false)
  })
})
