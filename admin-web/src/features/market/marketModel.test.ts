import { describe, expect, it } from 'vitest'
import { MOCK_INSTRUMENTS, MOCK_TICKERS } from '../../api/mock/market.ts'
import { stateNormal } from '../../api/mock/fixtures.ts'
import type { RestTicker, SymbolRow } from '../../api/types.ts'
import { buildMarketRows, buildRows, filterRows, paginate, sortRows, summarizeRows, type MarketRow } from './marketModel.ts'

const inst = (symbol: string, quote: string | undefined, over: Partial<SymbolRow> = {}): SymbolRow => ({
  symbol,
  trading_state: 'TRADING',
  price_scale: 2,
  qty_scale: 2,
  tick_size: '0.01',
  step_size: '0.01',
  min_qty: '0.01',
  ...(quote ? { quote_asset: quote, base_asset: 'X', quote_asset_scale: 2 } : {}),
  ...over,
})
const tk = (symbol: string, over: Partial<RestTicker> = {}): RestTicker => ({
  symbol,
  available: true,
  last: '1.00',
  change_pct: '0.000000',
  volume: '1.00',
  quote_volume: '10.00',
  trade_count: '1',
  bid_price: '1.00',
  ask_price: '1.01',
  ...over,
})

describe('buildRows', () => {
  it('available:false 的行数值全是 null，不是 0；即使后端多给了字段也不采信', () => {
    const rows = buildRows([{ symbol: 'A_B', available: false, last: '5', quote_volume: '99' }], [inst('A_B', 'B')])
    expect(rows[0]).toMatchObject({ available: false, last: null, quoteVolume: null, tradeCount: null, volume: null, changePct: null })
  })
  it('available:true 但缺字段：该字段为 null（读不到），不补 0', () => {
    const rows = buildRows([{ symbol: 'A_B', available: true, last: '1.0' }], null)
    expect(rows[0]).toMatchObject({ available: true, last: '1.0', quoteVolume: null, tradeCount: null })
  })
  it('行＝ticker 的品种（不凭合约表凭空添行），按名排序，并带上合约表的精度与状态', () => {
    const rows = buildRows([tk('B_USDT'), tk('A_USDT')], [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT', { trading_state: 'HALTED', price_scale: 4 }), inst('Z_USDT', 'USDT')])
    expect(rows.map((r) => r.symbol)).toEqual(['A_USDT', 'B_USDT'])
    expect(rows[1]).toMatchObject({ state: 'HALTED', priceScale: 4, quote: 'USDT', quoteScale: 2 })
  })
  it('计价币只取合约表，不从名字猜；没有合约表时为 null', () => {
    expect(buildRows([tk('BTC_USDT')], null)[0]).toMatchObject({ quote: null, state: null, priceScale: null })
    expect(buildRows([tk('BTC_USDT')], [inst('BTC_USDT', undefined)])[0]?.quote).toBeNull()
  })
})

it('风控状态缺失时不把公共交易模式显示为实时交易状态', () => {
  const instruments = [inst('A_USDT', 'USDT', { instrument: 1 }), inst('B_USDT', 'USDT', { instrument: 2, trading_state: 'HALTED' })]
  const rows = buildMarketRows([tk('A_USDT'), tk('B_USDT')], instruments, null)
  expect(rows.map((row) => row.state)).toEqual(['UNKNOWN', 'HALTED'])
  expect(rows[0]?.quoteVolume).toBe('10.00')
})

it('保留没有 ticker 的目录暂停行，未就绪的风控组不能证明交易中', () => {
  const instruments = [inst('A_USDT', 'USDT', { instrument: 1 }), inst('B_USDT', 'USDT', { instrument: 2, trading_state: 'HALTED' })]
  const risk = { ...stateNormal, groups: stateNormal.groups.map((group) => ({ ...group, ready: false })) }
  const rows = buildMarketRows([tk('A_USDT')], instruments, risk)
  expect(rows[0]?.state).toBe('UNKNOWN')
  expect(rows[1]).toMatchObject({ symbol: 'B_USDT', state: 'HALTED', available: false, quoteVolume: null })
})

describe('summarizeRows：按计价币分栏，不跨币相加', () => {
  it('不同计价币各一个合计', () => {
    const rows = buildRows(
      [tk('A_USDT', { quote_volume: '10.50' }), tk('B_USDT', { quote_volume: '2.25' }), tk('C_USDC', { quote_volume: '100.00' }), tk('D_BTC', { quote_volume: '0.5' })],
      [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT'), inst('C_USDC', 'USDC'), inst('D_BTC', 'BTC')],
    )
    const s = summarizeRows(rows)
    expect(s.byQuote.map((q) => [q.quote, q.total])).toEqual([
      ['BTC', '0.5'],
      ['USDC', '100.00'],
      ['USDT', '12.75'],
    ])
    expect(s.tradeCount).toBe('4')
    expect(s.active).toBe(4)
  })
  it('超过 2^53 的成交额与笔数精确', () => {
    const s = summarizeRows(
      buildRows(
        [tk('A_USDT', { quote_volume: '123456789012345678.123456', trade_count: '9007199254740993' }), tk('B_USDT', { quote_volume: '0.000001', trade_count: '1' })],
        [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT')],
      ),
    )
    expect(s.byQuote[0]?.total).toBe('123456789012345678.123457')
    expect(s.tradeCount).toBe('9007199254740994')
  })
  it('不可用的品种不计入、不当 0；全部不可用时笔数合计读不到（null）而不是 0', () => {
    const s = summarizeRows(buildRows([tk('A_USDT'), { symbol: 'B_USDT', available: false }], [inst('A_USDT', 'USDT'), inst('B_USDT', 'USDT')]))
    expect(s.active).toBe(1)
    expect(s.total).toBe(2)
    expect(s.byQuote[0]?.count).toBe(1)
    const none = summarizeRows(buildRows([{ symbol: 'B_USDT', available: false }], [inst('B_USDT', 'USDT')]))
    expect(none.tradeCount).toBeNull()
    expect(none.byQuote).toEqual([])
  })
  it('任一成交额读不到：该币合计为 null（显示「—」），不近似；其他币不受影响', () => {
    const s = summarizeRows(
      buildRows([tk('A_USDT', { quote_volume: '1.0' }), tk('B_USDT', { quote_volume: undefined }), tk('C_USDC', { quote_volume: '3.0' })], [
        inst('A_USDT', 'USDT'),
        inst('B_USDT', 'USDT'),
        inst('C_USDC', 'USDC'),
      ]),
    )
    expect(s.byQuote.find((q) => q.quote === 'USDT')?.total).toBeNull()
    expect(s.byQuote.find((q) => q.quote === 'USDC')?.total).toBe('3.0')
  })
  it('计价币未知的有数据品种不计入任何分栏，另计数', () => {
    const s = summarizeRows(buildRows([tk('A_USDT')], null))
    expect(s.byQuote).toEqual([])
    expect(s.noQuote).toBe(1)
  })
  it('mock fixture：三个计价币各一栏，BTC 栏 8 位小数', () => {
    const s = summarizeRows(buildRows(MOCK_TICKERS, MOCK_INSTRUMENTS))
    expect(s.byQuote.map((q) => q.quote)).toEqual(['BTC', 'USDC', 'USDT'])
    expect(s.byQuote.find((q) => q.quote === 'BTC')?.total).toBe('273.88345678')
    expect(s.active).toBe(MOCK_TICKERS.filter((t) => t.available).length)
  })
})

describe('sortRows：数值列按十进制字符串比较，不经 Number', () => {
  const mk = (pairs: [string, string | null][], field: 'quoteVolume' | 'changePct' | 'last'): MarketRow[] =>
    pairs.map(([symbol, v]) => ({ ...buildRows([tk(symbol)], null)[0], [field]: v, available: v !== null }) as MarketRow)

  it('大数与小数位不等', () => {
    const rows = mk(
      [
        ['A', '9007199254740993'],
        ['B', '9007199254740992'],
        ['C', '10'],
        ['D', '9.5'],
        ['E', '9.50001'],
        ['F', '123456789012345678.123456'],
      ],
      'quoteVolume',
    )
    expect(sortRows(rows, 'quote_volume', 'desc').map((r) => r.symbol)).toEqual(['F', 'A', 'B', 'C', 'E', 'D'])
    expect(sortRows(rows, 'quote_volume', 'asc').map((r) => r.symbol)).toEqual(['D', 'E', 'C', 'B', 'A', 'F'])
  })
  it('负涨跌幅字符串', () => {
    const rows = mk(
      [
        ['A', '-1.250000'],
        ['B', '-10.000000'],
        ['C', '0.000000'],
        ['D', '2.100000'],
      ],
      'changePct',
    )
    expect(sortRows(rows, 'change_pct', 'asc').map((r) => r.symbol)).toEqual(['B', 'A', 'C', 'D'])
    expect(sortRows(rows, 'change_pct', 'desc').map((r) => r.symbol)).toEqual(['D', 'C', 'A', 'B'])
  })
  it('暂无数据的行无论升降序都排最后；同值按名升序', () => {
    const rows = mk(
      [
        ['A', null],
        ['B', '1'],
        ['C', '1'],
        ['D', '2'],
      ],
      'last',
    )
    expect(sortRows(rows, 'last', 'asc').map((r) => r.symbol)).toEqual(['B', 'C', 'D', 'A'])
    expect(sortRows(rows, 'last', 'desc').map((r) => r.symbol)).toEqual(['D', 'B', 'C', 'A'])
  })
  it('文本列：交易对、计价币（未知排最后）', () => {
    const rows = buildRows([tk('B_USDT'), tk('A_USDC'), tk('C_X')], [inst('B_USDT', 'USDT'), inst('A_USDC', 'USDC')])
    expect(sortRows(rows, 'symbol', 'desc').map((r) => r.symbol)).toEqual(['C_X', 'B_USDT', 'A_USDC'])
    expect(sortRows(rows, 'quote', 'asc').map((r) => r.symbol)).toEqual(['A_USDC', 'B_USDT', 'C_X'])
    expect(sortRows(rows, 'quote', 'desc').map((r) => r.symbol)).toEqual(['B_USDT', 'A_USDC', 'C_X'])
  })
  it('不改动入参', () => {
    const rows = buildRows([tk('B'), tk('A')], null)
    sortRows(rows, 'symbol', 'asc')
    expect(rows.map((r) => r.symbol)).toEqual(['A', 'B'])
  })
})

describe('filterRows', () => {
  const rows = buildRows([tk('BTC_USDT'), tk('ETH_BTC'), tk('SOL_USDT')], null)
  it('名称子串，不分大小写，空白忽略', () => {
    expect(filterRows(rows, 'btc').map((r) => r.symbol)).toEqual(['BTC_USDT', 'ETH_BTC'])
    expect(filterRows(rows, '  sol ').map((r) => r.symbol)).toEqual(['SOL_USDT'])
    expect(filterRows(rows, '').length).toBe(3)
    expect(filterRows(rows, 'zzz')).toEqual([])
  })
})

describe('paginate', () => {
  const all = Array.from({ length: 45 }, (_, i) => i + 1)
  it('页大小与范围', () => {
    const p = paginate(all, 1, 20)
    expect(p).toMatchObject({ page: 1, pages: 3, total: 45, from: 1, to: 20 })
    expect(p.items).toHaveLength(20)
    expect(paginate(all, 3, 20)).toMatchObject({ page: 3, from: 41, to: 45 })
    expect(paginate(all, 1, 50)).toMatchObject({ pages: 1, to: 45 })
    expect(paginate(all, 1, 100).items).toHaveLength(45)
  })
  it('越界回到最后一页；小于 1 回到第 1 页', () => {
    expect(paginate(all, 99, 20).page).toBe(3)
    expect(paginate(all, 99, 20).items).toEqual([41, 42, 43, 44, 45])
    expect(paginate(all, 0, 20).page).toBe(1)
    expect(paginate(all, -4, 20).page).toBe(1)
  })
  it('空列表：1 页、0 条', () => {
    expect(paginate([], 5, 20)).toMatchObject({ page: 1, pages: 1, total: 0, from: 0, to: 0, items: [] })
  })
  it('刚好整除', () => {
    expect(paginate(Array.from({ length: 40 }, (_, i) => i), 2, 20)).toMatchObject({ pages: 2, from: 21, to: 40 })
  })
})
