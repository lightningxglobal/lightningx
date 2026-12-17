import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { UnreachableError } from '../../api/client.ts'
import type { MarketApi } from '../../api/market.ts'
import { MOCK_INSTRUMENTS, createMockMarketApi } from '../../api/mock/market.ts'
import type { RestTicker, SymbolRow } from '../../api/types.ts'
import { mountApp } from '../../test-utils.ts'
import { buildInstrumentRows, searchInstruments } from './instrumentModel.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
})

async function open(market: MarketApi = createMockMarketApi(null)) {
  const m = await mountApp('/instruments', { token: 'mock:resumer', market })
  await vi.waitFor(() => expect(m.wrapper.find('[data-testid="instruments-loading"]').exists()).toBe(false))
  await flushPromises()
  return m
}

describe('instrumentModel', () => {
  it('行＝合约表；ticker 缺失或 available:false 时数值为 null 而不是 0', () => {
    const rows = buildInstrumentRows(MOCK_INSTRUMENTS.slice(0, 2), [{ symbol: 'AVAX_USDT', available: false } as RestTicker])
    expect(rows).toHaveLength(2)
    expect(rows.every((r) => r.last === null && !r.hasTicker)).toBe(true)
    expect(searchInstruments(rows, 'avax')).toHaveLength(1)
    expect(searchInstruments(rows, 'usdt')).toHaveLength(2)
  })
})

describe('合约页', () => {
  it('主路径：列表、精度、状态；已接入合约目录，只读角色没有上币／下币入口', async () => {
    const { wrapper: w } = await open()
    expect(w.find('[data-testid="catalog-card"]').exists()).toBe(true)
    expect(w.find('[data-testid="open-registerInstrument"]').exists()).toBe(false)
    const row = w.find('[data-testid="inst-row-BTC_USDT"]')
    expect(row.text()).toContain('BTC')
    expect(row.text()).toContain('65,123.45')
    expect(row.text()).toContain('交易中')
    expect(w.find('[data-testid="instruments-table"]').text()).toContain('只许平仓')
    expect(w.find('[data-testid="placeholder-page"]').exists()).toBe(false)
  })

  it('结算资产使用公开合约值，缺失时保留未知', async () => {
    const market = {
      ticker: async () => [],
      instruments: async () => [
        { ...MOCK_INSTRUMENTS[0]!, symbol: 'BTC_USD', quote_asset: 'USD', settle_asset: 'BTC' },
        { ...MOCK_INSTRUMENTS[0]!, symbol: 'ETH_USD', quote_asset: 'USD' },
      ],
    }
    const { wrapper } = await open(market)
    expect(wrapper.get('[data-testid="inst-row-BTC_USD"]').findAll('td')[3]!.text()).toBe('BTC')
    expect(wrapper.get('[data-testid="inst-row-ETH_USD"]').findAll('td')[3]!.text()).toBe('—')
    wrapper.unmount()
  })

  it('点击行展开详情，再点收起', async () => {
    const { wrapper: w } = await open()
    await w.find('[data-testid="inst-toggle-BTC_USDT"]').trigger('click')
    const d = w.find('[data-testid="inst-detail-BTC_USDT"]')
    expect(d.text()).toContain('18,211.123456') // qty_scale 6，成交量
    expect(d.text()).toContain('最小数量')
    await w.find('[data-testid="inst-toggle-BTC_USDT"]').trigger('click')
    expect(w.find('[data-testid="inst-detail-BTC_USDT"]').exists()).toBe(false)
  })

  it('搜索与分页', async () => {
    const instruments: SymbolRow[] = Array.from({ length: 45 }, (_, i) => ({
      symbol: `C${String(i + 1).padStart(3, '0')}_USDT`,
      trading_state: 'TRADING',
      price_scale: 2,
      qty_scale: 2,
      tick_size: '0.01',
      step_size: '0.01',
      min_qty: '0.01',
      base_asset: `C${i + 1}`,
      quote_asset: 'USDT',
      quote_asset_scale: 2,
    }))
    const market: MarketApi = { ticker: async () => [], instruments: async () => structuredClone(instruments) }
    const { wrapper: w } = await open(market)
    expect(w.findAll('[data-testid^="inst-row-"]')).toHaveLength(20)
    expect(w.find('[data-testid="pager-total"]').text()).toContain('共 45')
    await w.find('[data-testid="instruments-search"] input').setValue('C045')
    expect(w.findAll('[data-testid^="inst-row-"]')).toHaveLength(1)
    await w.find('[data-testid="instruments-search"] input').setValue('zzz')
    expect(w.find('[data-testid="instruments-empty-search"]').exists()).toBe(true)
  })

  it('行情下线：合约表读不到时给错误态；只有 ticker 读不到时行仍在、价量为「—」并有具名提示', async () => {
    const down: MarketApi = {
      ticker: async () => {
        throw new UnreachableError()
      },
      instruments: async () => {
        throw new UnreachableError()
      },
    }
    const a = await open(down)
    expect(a.wrapper.find('[data-testid="instruments-error"]').exists()).toBe(true)
    document.body.innerHTML = ''
    const noTicker: MarketApi = { ...createMockMarketApi(null), ticker: down.ticker }
    const { wrapper: w } = await open(noTicker)
    expect(w.find('[data-testid="ticker-down"]').exists()).toBe(true)
    expect(w.find('[data-testid="inst-row-BTC_USDT"]').text()).not.toContain('65,123.45')
    expect(w.find('[data-testid="inst-row-BTC_USDT"]').text()).toContain('—')
  })
})
