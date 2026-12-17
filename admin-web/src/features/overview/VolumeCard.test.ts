import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { UnreachableError, type AdminApi } from '../../api/client.ts'
import type { MarketApi } from '../../api/market.ts'
import { MOCK_INSTRUMENTS, MOCK_TICKERS, createMockMarketApi } from '../../api/mock/market.ts'
import type { RestTicker, SymbolRow } from '../../api/types.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { stateNormal } from '../../api/mock/fixtures.ts'
import type { StateResponse } from '../../api/types.ts'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { baseApi, mountApp } from '../../test-utils.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
})

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)

async function open(market: MarketApi) {
  const m = await mountApp('/', { token: 'mock:resumer', market })
  await vi.waitFor(() => expect(q(m.wrapper, 'kpi-volume').attributes('data-view')).not.toBe('loading'))
  await flushPromises()
  return m
}

const inst = (symbol: string, quote: string, scale = 2): SymbolRow => ({
  symbol,
  trading_state: 'TRADING',
  price_scale: 2,
  qty_scale: 2,
  tick_size: '0.01',
  step_size: '0.01',
  min_qty: '0.01',
  base_asset: 'X',
  quote_asset: quote,
  quote_asset_scale: scale,
})
const tk = (symbol: string, quote_volume?: string): RestTicker => ({ symbol, available: true, ...(quote_volume ? { quote_volume } : {}) })
const api = (tickers: RestTicker[], instruments: SymbolRow[] | Error): MarketApi => ({
  ticker: async () => structuredClone(tickers),
  instruments: async () => {
    if (instruments instanceof Error) throw instruments
    return structuredClone(instruments)
  },
})

describe('总览：24 小时成交额卡', () => {
  it('放在第一位，标「约 24h」，按计价币分栏（USDT／USDC／BTC 各一个数），含大数', async () => {
    const { wrapper: w } = await open(createMockMarketApi(null))
    expect(q(w, 'kpi-row').find('[data-testid="kpi-volume"]').exists()).toBe(false) // 独立块，不在 state 的指标行里
    const c = q(w, 'kpi-volume')
    expect(c.text()).toContain('24 小时成交额')
    expect(c.text()).toContain('约 24h')
    expect(q(w, 'volume-USDT').text()).toContain('2,971,548,646')
    expect(q(w, 'volume-USDT').text()).toContain('.302356')
    expect(q(w, 'volume-USDC').text()).toContain('47,750,246')
    expect(q(w, 'volume-BTC').text()).toContain('273')
    expect(q(w, 'volume-BTC').text()).toContain('.88345678')
    expect(w.findAll('[data-testid^="volume-"][class~="col"]')).toHaveLength(3)
    expect(q(w, 'volume-missing').text()).toBe('3 个品种暂无数据')
  })

  it('不跨币相加：USDT 与 USDC 的数相同时仍是两栏，各自是自己的数', async () => {
    const { wrapper: w } = await open(api([tk('A_USDT', '5.00'), tk('B_USDC', '5.00')], [inst('A_USDT', 'USDT'), inst('B_USDC', 'USDC')]))
    expect(q(w, 'volume-USDT').text()).toContain('5.00')
    expect(q(w, 'volume-USDC').text()).toContain('5.00')
    expect(q(w, 'kpi-volume').text()).not.toContain('10.00')
  })

  it('整张卡是指向 /market 的链接：可聚焦；点击进入市场统计', async () => {
    const { wrapper: w, router } = await open(createMockMarketApi(null))
    const link = q(w, 'kpi-volume')
    expect(link.element.tagName).toBe('A')
    expect(link.attributes('href')).toBe('/market')
    expect((link.element as HTMLElement).tabIndex).toBeGreaterThanOrEqual(0)
    await link.trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.path).toBe('/market'))
    await flushPromises()
    expect(q(w, 'market-page').exists()).toBe(true)
  })

  it('加载中：Skeleton，不显示数字', async () => {
    const never: MarketApi = { ticker: () => new Promise(() => {}), instruments: async () => [] }
    const { wrapper: w } = await mountApp('/', { token: 'mock:resumer', market: never })
    await vi.waitFor(() => expect(q(w, 'kpi-volume').exists()).toBe(true))
    expect(q(w, 'kpi-volume').attributes('data-view')).toBe('loading')
    expect(q(w, 'kpi-volume').find('[aria-busy="true"]').exists()).toBe(true)
    expect(q(w, 'volume-cols').exists()).toBe(false)
  })

  it('9001：「行情统计未部署」，没有数字，更没有 0', async () => {
    const { wrapper: w } = await open(createMockMarketApi('market-9001'))
    expect(q(w, 'volume-state').text()).toBe('行情统计未部署')
    expect(q(w, 'volume-cols').exists()).toBe(false)
    expect(q(w, 'kpi-volume').text()).not.toMatch(/(^|[^\d])0([^\d]|$)/) // 没有单独的 0
  })

  it('3014：具名「行情接口限流」；其他错误：「取不到行情统计」带原因', async () => {
    const m3 = await open(createMockMarketApi('market-3014'))
    expect(q(m3.wrapper, 'volume-state').text()).toBe('行情接口限流')
    const me = await open(createMockMarketApi('market-error'))
    expect(q(me.wrapper, 'volume-state').text()).toBe('取不到行情统计')
    expect(q(me.wrapper, 'kpi-volume').text()).toContain('后台不可达')
  })

  it('空：「暂无行情数据」，不显示 0', async () => {
    const { wrapper: w } = await open(createMockMarketApi('market-empty'))
    expect(q(w, 'volume-state').text()).toBe('暂无行情数据')
    expect(q(w, 'volume-cols').exists()).toBe(false)
  })

  it('全部品种 available:false：「暂无行情数据」并说明 N 个品种暂无数据，不显示 0', async () => {
    const { wrapper: w } = await open(api([{ symbol: 'A_USDT', available: false }, { symbol: 'B_USDT', available: false }], [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT')]))
    expect(q(w, 'volume-state').text()).toBe('暂无行情数据')
    expect(q(w, 'kpi-volume').text()).toContain('2 个品种暂无数据')
    expect(q(w, 'volume-cols').exists()).toBe(false)
  })

  it('取不到合约表：无法按计价币分栏，不显示数字（不从名字猜计价币）', async () => {
    const { wrapper: w } = await open(api(MOCK_TICKERS, new UnreachableError()))
    expect(q(w, 'volume-state').text()).toBe('无法按计价币分栏')
    expect(q(w, 'volume-cols').exists()).toBe(false)
  })

  it('合约表没有计价币字段：同样不显示数字', async () => {
    const noExt = MOCK_INSTRUMENTS.map(({ symbol, trading_state, price_scale, qty_scale, tick_size, step_size, min_qty }) => ({ symbol, trading_state, price_scale, qty_scale, tick_size, step_size, min_qty }))
    const { wrapper: w } = await open(api(MOCK_TICKERS, noExt))
    expect(q(w, 'volume-state').text()).toBe('无法按计价币分栏')
  })

  it('某币有成交额读不到：该栏显示「—」而不是近似', async () => {
    const { wrapper: w } = await open(api([tk('A_USDT', '1.00'), tk('B_USDT'), tk('C_USDC', '3.00')], [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT'), inst('C_USDC', 'USDC')]))
    expect(q(w, 'volume-USDT').text()).toContain('—')
    expect(q(w, 'volume-USDT').text()).not.toContain('1.00')
    expect(q(w, 'volume-USDC').text()).toContain('3.00')
  })

  it('刷新失败：旧数据灰显并对读屏隐藏，标上次成功与原因；链接本身仍可聚焦', async () => {
    const { wrapper: w } = await open(createMockMarketApi('market-flaky'))
    expect(q(w, 'kpi-volume').attributes('data-stale')).toBe('false')
    // 页面上的刷新控件属于 state；ticker 与它独立，这里直接触发 ticker 数据源的刷新（第 2 次调用失败）
    const { acquireSource } = await import('../../shared/refresh/dataSource.ts')
    const { TICKER_KEY } = await import('../market/useMarketSources.ts')
    const src = acquireSource({ key: TICKER_KEY, fetch: async () => [], defaultIntervalMs: 1, minIntervalMs: 1, backoffMaxMs: 1 }) // 同 key：沿用已有数据源
    await src.refresh()
    await flushPromises()
    expect(q(w, 'kpi-volume').attributes('data-stale')).toBe('true')
    expect(q(w, 'volume-cols').attributes('aria-hidden')).toBe('true')
    expect(q(w, 'volume-stale').text()).toContain('旧数据')
    expect(q(w, 'volume-stale').text()).toContain('后台不可达')
    expect(q(w, 'kpi-volume').attributes('aria-hidden')).toBeUndefined()
  })

  it('英文界面', async () => {
    const { wrapper: w, i18n } = await open(createMockMarketApi(null))
    i18n.global.locale.value = 'en'
    await flushPromises()
    expect(q(w, 'kpi-volume').text()).toContain('24h turnover')
    expect(q(w, 'volume-missing').text()).toBe('3 symbols have no data')
  })
})

describe('成交额卡：数字绝不在中间折行', () => {
  // 极端大数的专用夹具（不在默认 mock 里）：2^53 以上、20 位以上整数
  const HUGE = '123456789012345678.123456'
  const huge = () => api([tk('A_USDT', HUGE), tk('B_USDC', '47750246.556789')], [inst('A_USDT', 'USDT', 6), inst('B_USDC', 'USDC', 6)])

  it('极端大数：完整值不失真，整数／小数各自是 nowrap 元素，title 带完整值，并进入 compact', async () => {
    const { wrapper: w } = await open(huge())
    const col = q(w, 'volume-USDT')
    expect(col.text()).toContain('123,456,789,012,345,678.123456')
    const num = col.find('[data-testid="volume-num"]')
    expect(num.attributes('title')).toBe('123,456,789,012,345,678.123456')
    expect(num.find('.num-int').text()).toBe('123,456,789,012,345,678')
    expect(num.find('.num-frac').text()).toBe('.123456')
    expect(q(w, 'volume-cols').classes()).toContain('compact')
    // USDC 同样有 title
    expect(q(w, 'volume-USDC').find('[data-testid="volume-num"]').attributes('title')).toBe('47,750,246.556789')
  })

  it('样式钉住 nowrap：数字容器、整数、小数三条规则都含 white-space: nowrap，且有省略与 min-width:0', () => {
    // jsdom 不应用 SFC 的 scoped 样式，故直接核对源码里的规则块
    const src = readFileSync(resolve(process.cwd(), 'src/features/overview/VolumeCard.vue'), 'utf8')
    const rule = (sel: string) => {
      const m = src.match(new RegExp(`(^|\\n)${sel.replace(/[.]/g, '\\.')}\\s*\\{([^}]*)\\}`))
      expect(m, `找不到规则 ${sel}`).not.toBeNull()
      return m![2]!
    }
    expect(rule('.big')).toMatch(/white-space:\s*nowrap/)
    expect(rule('.big')).toMatch(/text-overflow:\s*ellipsis/)
    expect(rule('.col')).toMatch(/min-width:\s*0/)
    const both = src.match(/\.num-int,\s*\.num-frac\s*\{([^}]*)\}/)
    expect(both?.[1]).toMatch(/white-space:\s*nowrap/)
  })
})

describe('成交额卡与 state 互相独立', () => {
  const adminWith = (state: () => Promise<StateResponse>): AdminApi => ({ ...baseApi, whoami: createMockApi(() => 'mock:resumer').whoami, state })

  it('state 失败：总览显示错误卡，成交额卡照常显示数字', async () => {
    const admin = adminWith(async () => {
      throw new UnreachableError()
    })
    const m = await mountApp('/', { token: 'mock:resumer', api: admin, market: createMockMarketApi(null) })
    await vi.waitFor(() => expect(q(m.wrapper, 'volume-cols').exists()).toBe(true))
    expect(q(m.wrapper, 'overview-error').exists()).toBe(true)
    expect(q(m.wrapper, 'kpi-volume').attributes('data-view')).toBe('ok')
    expect(q(m.wrapper, 'volume-USDT').exists()).toBe(true)
  })

  it('state 加载中：成交额卡照常显示', async () => {
    const admin = adminWith(() => new Promise(() => {}))
    const m = await mountApp('/', { token: 'mock:resumer', api: admin, market: createMockMarketApi(null) })
    await vi.waitFor(() => expect(q(m.wrapper, 'volume-cols').exists()).toBe(true))
    expect(q(m.wrapper, 'overview-loading').exists()).toBe(true)
  })

  it('state 旧数据灰显：成交额卡不灰显、不 aria-hidden；state 内容 aria-hidden 且 inert（里面不可聚焦）', async () => {
    let calls = 0
    const admin = adminWith(async () => {
      calls += 1
      if (calls > 1) throw new UnreachableError()
      return structuredClone(stateNormal)
    })
    const m = await mountApp('/', { token: 'mock:resumer', api: admin, market: createMockMarketApi(null) })
    await vi.waitFor(() => expect(q(m.wrapper, 'volume-cols').exists()).toBe(true))
    await vi.waitFor(() => expect(q(m.wrapper, 'overview-content').exists()).toBe(true))
    await q(m.wrapper, 'refresh-now').trigger('click')
    await vi.waitFor(() => expect(q(m.wrapper, 'overview-content').attributes('data-stale')).toBe('true'))
    expect(q(m.wrapper, 'overview-inner').attributes('aria-hidden')).toBe('true')
    expect(q(m.wrapper, 'overview-inner').attributes('inert')).toBeDefined()
    const card = q(m.wrapper, 'kpi-volume')
    expect(card.attributes('data-stale')).toBe('false')
    expect(card.attributes('aria-hidden')).toBeUndefined()
    expect(q(m.wrapper, 'volume-cols').attributes('aria-hidden')).toBeUndefined()
    expect(card.element.closest('[inert]')).toBeNull()
    expect(card.element.closest('[aria-hidden="true"]')).toBeNull()
  })

  it('ticker 失败：风控组卡与指标行不受影响', async () => {
    const m = await mountApp('/', { token: 'mock:resumer', market: createMockMarketApi('market-error') })
    await vi.waitFor(() => expect(q(m.wrapper, 'volume-state').exists()).toBe(true))
    await vi.waitFor(() => expect(q(m.wrapper, 'group-card-1').exists()).toBe(true))
    expect(q(m.wrapper, 'group-card-1').text()).toContain('就绪')
    expect(q(m.wrapper, 'overview-content').attributes('data-stale')).toBe('false')
    expect(q(m.wrapper, 'kpi-ready').text()).toContain('2')
  })
})
