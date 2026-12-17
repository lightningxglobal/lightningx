import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { ApiError, UnreachableError } from '../../api/client.ts'
import type { MarketApi } from '../../api/market.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { stateNormal } from '../../api/mock/fixtures.ts'
import { MOCK_INSTRUMENTS, MOCK_TICKERS, createMockMarketApi } from '../../api/mock/market.ts'
import type { RestTicker, SymbolRow } from '../../api/types.ts'
import { mountApp } from '../../test-utils.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
})

const TOKEN = 'mock:resumer'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const symbols = (w: W) => w.findAll('[data-testid="market-table"] tbody tr .sym').map((e) => e.text())

function gen(n: number): { tickers: RestTicker[]; instruments: SymbolRow[] } {
  const instruments: SymbolRow[] = []
  const tickers: RestTicker[] = []
  for (let i = 1; i <= n; i++) {
    const symbol = `C${String(i).padStart(3, '0')}_USDT`
    instruments.push({ symbol, trading_state: 'TRADING', price_scale: 2, qty_scale: 2, tick_size: '0.01', step_size: '0.01', min_qty: '0.01', base_asset: `C${i}`, quote_asset: 'USDT', quote_asset_scale: 2 })
    tickers.push({ symbol, available: true, last: `${i}.00`, change_pct: '1.000000', volume: '1.00', quote_volume: `${i}.00`, trade_count: String(i), bid_price: `${i}.00`, ask_price: `${i}.01` })
  }
  return { tickers, instruments }
}
function apiOf(get: () => { tickers: RestTicker[]; instruments: SymbolRow[] }): MarketApi {
  return { ticker: async () => structuredClone(get().tickers), instruments: async () => structuredClone(get().instruments) }
}

// 等首次取数落定（数据源首次取数走 setTimeout(0)，一次 flushPromises 不一定够）。
async function open(path: string, market: MarketApi = createMockMarketApi(null)) {
  const m = await mountApp(path, { token: TOKEN, market })
  await vi.waitFor(() => expect(m.wrapper.find('[data-testid="market-loading"]').exists()).toBe(false))
  await flushPromises()
  return m
}

describe('市场统计页：逐行列出全部交易对', () => {
  it('按风控组区分全停、部分暂停和交易中，无 ticker 的合约仍显示', async () => {
    const { tickers, instruments } = gen(4)
    for (const [index, instrument] of instruments.entries()) instrument.instrument = index + 1
    instruments[0]!.symbol = 'BTCT_USDT'
    const api = createMockApi(() => TOKEN)
    api.state = async () => ({
      ...stateNormal,
      groups: stateNormal.groups.map((group, index) => ({
        ...group,
        trading_halt: { platform: false, count: '1', instruments: index === 0 ? ['1', '2'] : ['1'], overflow: false, gen: '1', scope: 'instrument' },
      })),
    })
    const { wrapper: w } = await mountApp('/market', { token: TOKEN, api, market: apiOf(() => ({ tickers: tickers.slice(1), instruments })) })
    const row = (symbol: string) => q(w, 'market-table').findAll('tbody tr').find((r) => r.find('.sym').text() === symbol)
    await vi.waitFor(() => expect(row('BTCT_USDT')?.text()).toContain('已暂停'))
    expect(row('BTCT_USDT')?.text()).toContain('暂无数据')
    expect(row('C002_USDT')?.text()).toContain('部分暂停')
    expect(row('C003_USDT')?.text()).toContain('交易中')
  })

  it('fixture：14 行；列、状态徽章、计价币、涨跌图标', async () => {
    const { wrapper: w } = await open('/market')
    expect(q(w, 'market-page').exists()).toBe(true)
    expect(symbols(w)).toHaveLength(MOCK_TICKERS.length)
    const text = q(w, 'market-table').text()
    for (const h of ['交易对', '计价币', '最新价', '涨跌幅', '24h 成交量（基础币）', '24h 成交额（计价币）', '成交笔数', '买一／卖一', '交易状态']) expect(text).toContain(h)
    for (const s of ['交易中', '只许平仓', '已暂停', '未上市']) expect(text).toContain(s)
    expect(q(w, 'market-approx').text()).toBe('约 24h')
    const rows = w.findAll('[data-testid="market-table"] tbody tr')
    const btc = rows.find((r) => r.text().includes('BTC_USDT'))
    expect(btc?.text()).toContain('65,123.45') // price_scale 2，千分位
    expect(btc?.text()).toContain('18,211.123456') // qty_scale 6
    expect(btc?.text()).toContain('1,181,923,457.123456')
    expect(btc?.text()).toContain('1,204,331')
    expect(btc?.text()).toContain('65,123.40 / 65,123.50')
    expect(btc?.find('.chg').attributes('data-tone')).toBe('up')
    expect(btc?.find('.chg').text()).toContain('▲')
    expect(btc?.find('.chg').text()).toContain('+1.738785%')
    const doge = rows.find((r) => r.text().includes('DOGE_USDT'))
    expect(doge?.find('.chg').attributes('data-tone')).toBe('down')
    expect(doge?.find('.chg').text()).toContain('▼')
    expect(doge?.find('.chg').text()).toContain('-4.00%')
    expect(doge?.text()).toContain('980,000,000') // qty_scale 0
    const flat = rows.find((r) => r.text().includes('SOL_BTC'))
    expect(flat?.find('.chg').attributes('data-tone')).toBe('flat')
    expect(flat?.find('.chg').text()).toContain('0.00%')
  })

  it('大数不失真（2^53 以上）', async () => {
    const { wrapper: w } = await open('/market')
    const t = q(w, 'market-table').text()
    expect(t).toContain('9,007,199,254,740,993')
    expect(t).toContain('48,211,305.250000')
  })

  it('available:false：「暂无数据」、行灰显、数值列全是「—」，不是 0', async () => {
    const { wrapper: w } = await open('/market')
    const rows = w.findAll('[data-testid="market-table"] tbody tr').filter((r) => r.find('[data-testid="row-nodata"]').exists())
    expect(rows.map((r) => r.find('.sym').text()).sort()).toEqual(['BNB_USDT', 'LINK_USDT', 'SOL_USDC'])
    for (const r of rows) {
      expect(r.attributes('data-tone')).toBe('muted')
      const nums = r.findAll('td.num').map((td) => td.text())
      expect(nums).toHaveLength(7)
      for (const n of nums) expect(n).toBe('—')
    }
  })

  it('汇总条：按计价币分栏、笔数合计（大数精确）、活跃合约数', async () => {
    const { wrapper: w } = await open('/market')
    expect(q(w, 'sum-quote-USDT').text()).toContain('2,971,548,646.302356') // 7 个 USDT 品种之和
    expect(q(w, 'sum-quote-USDC').text()).toContain('47,750,246.556789')
    expect(q(w, 'sum-quote-BTC').text()).toContain('273.88345678')
    expect(q(w, 'sum-trades').text()).toContain('9,007,199,256,802,438') // 单项 9007199254740993 已超 2^53，加上其余 2,061,445 笔，合计必须精确
    expect(q(w, 'sum-active').text()).toContain('11 / 14')
    expect(q(w, 'market-summary').text()).toContain('不同计价币不相加')
  })

  it('搜索：名称子串；无匹配有具名空状态；清除搜索回到全部；汇总不随搜索变', async () => {
    const { wrapper: w, router } = await open('/market')
    await q(w, 'market-search').find('input').setValue('btc')
    await flushPromises()
    expect(symbols(w)).toEqual(['BTC_USDC', 'BTC_USDT', 'ETH_BTC', 'SOL_BTC'])
    expect(router.currentRoute.value.query['q']).toBe('btc')
    expect(q(w, 'sum-active').text()).toContain('11 / 14')
    await q(w, 'market-search').find('input').setValue('zzzz')
    await flushPromises()
    expect(q(w, 'market-empty-search').text()).toContain('没有匹配的交易对')
    await q(w, 'market-empty-search').find('button').trigger('click')
    await flushPromises()
    expect(symbols(w)).toHaveLength(14)
    expect(router.currentRoute.value.query['q']).toBeUndefined()
  })

  it('排序：点列头切换方向并回第 1 页；aria-sort 与图标；数值列字符串比较', async () => {
    const { wrapper: w, router } = await open('/market')
    await q(w, 'sort-quote_volume').trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.query).toMatchObject({ sort: 'quote_volume', dir: 'desc' })
    // BTC_USDT 1,181,923,457 > PEPE 738,590,337 > ETH_USDT 523,411,200；暂无数据在最后
    expect(symbols(w).slice(0, 3)).toEqual(['BTC_USDT', 'PEPE_USDT', 'ETH_USDT'])
    expect(symbols(w).slice(-3).sort()).toEqual(['BNB_USDT', 'LINK_USDT', 'SOL_USDC'])
    const th = () => w.findAll('th').find((e) => e.find('[data-testid="sort-quote_volume"]').exists())
    expect(th()?.attributes('aria-sort')).toBe('descending')
    expect(th()?.text()).toContain('▼')
    await q(w, 'sort-quote_volume').trigger('click')
    await flushPromises()
    expect(th()?.attributes('aria-sort')).toBe('ascending')
    expect(th()?.text()).toContain('▲')
    expect(symbols(w).slice(-3).sort()).toEqual(['BNB_USDT', 'LINK_USDT', 'SOL_USDC']) // 升序时暂无数据仍在最后
    await q(w, 'sort-change_pct').trigger('click')
    await flushPromises()
    expect(symbols(w)[0]).toBe('AVAX_USDT') // 8.912300 最大
  })
})

describe('市场统计页：分页', () => {
  const data = gen(45)
  const mk = () => apiOf(() => data)

  it('默认每页 20：共 45 条第 1–20 条；下一页、上一页；边界按钮禁用', async () => {
    const { wrapper: w, router } = await open('/market', mk())
    expect(symbols(w)).toHaveLength(20)
    expect(q(w, 'pager-total').text()).toBe('共 45 个交易对，第 1–20 条')
    expect(q(w, 'pager-page').text()).toBe('第 1 / 3 页')
    expect(q(w, 'pager-prev').attributes('disabled')).toBeDefined()
    await q(w, 'pager-next').trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.query['page']).toBe('2')
    expect(symbols(w)[0]).toBe('C021_USDT')
    await q(w, 'pager-next').trigger('click')
    await flushPromises()
    expect(symbols(w)).toHaveLength(5)
    expect(q(w, 'pager-total').text()).toBe('共 45 个交易对，第 41–45 条')
    expect(q(w, 'pager-next').attributes('disabled')).toBeDefined()
    await q(w, 'pager-prev').trigger('click')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 2 / 3 页')
  })

  it('每页条数 20／50／100；改页大小回第 1 页', async () => {
    const { wrapper: w, router } = await open('/market?page=3', mk())
    expect(q(w, 'pager-page').text()).toBe('第 3 / 3 页')
    await q(w, 'pager-size').find('select').setValue('50')
    await flushPromises()
    expect(symbols(w)).toHaveLength(45)
    expect(q(w, 'pager-page').text()).toBe('第 1 / 1 页')
    expect(router.currentRoute.value.query['size']).toBe('50')
    expect(router.currentRoute.value.query['page']).toBeUndefined()
    expect(w.findAll('[data-testid="pager-size"] option').map((o) => o.text())).toEqual(['20', '50', '100'])
  })

  it('跳转第 N 页；越界跳到最后一页；非数字忽略', async () => {
    const { wrapper: w } = await open('/market', mk())
    await q(w, 'pager-jump').find('input').setValue('2')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 2 / 3 页')
    await q(w, 'pager-jump').find('input').setValue('99')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 3 / 3 页')
    await q(w, 'pager-jump').find('input').setValue('abc')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 3 / 3 页')
  })

  it('排序与搜索变化回第 1 页', async () => {
    const { wrapper: w, router } = await open('/market?page=3', mk())
    await q(w, 'sort-last').trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.query['page']).toBeUndefined()
    expect(q(w, 'pager-page').text()).toBe('第 1 / 3 页')
    await q(w, 'pager-next').trigger('click')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 2 / 3 页')
    await q(w, 'market-search').find('input').setValue('C04')
    await flushPromises()
    expect(router.currentRoute.value.query['page']).toBeUndefined()
    expect(q(w, 'pager-page').text()).toBe('第 1 / 1 页')
    expect(symbols(w)).toHaveLength(6) // C040–C045
  })

  it('刷新数据时保持当前页与排序；当前页超出范围回到最后一页', async () => {
    let cur = gen(45)
    const { wrapper: w, router } = await open('/market?sort=last&dir=desc&page=2', apiOf(() => cur))
    expect(symbols(w)[0]).toBe('C025_USDT') // 降序第 2 页首行 = 第 21 大 = 25
    cur = gen(45) // 数据不变：页与排序不动
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 2 / 3 页')
    expect(symbols(w)[0]).toBe('C025_USDT')
    // 数据缩到 25 条：只剩 2 页，且当前页仍有数据 → 保持第 2 页
    cur = gen(25)
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 2 / 2 页')
    // 缩到 15 条：只有 1 页，第 2 页越界 → 回到最后一页，URL 同步
    cur = gen(15)
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'pager-page').text()).toBe('第 1 / 1 页')
    expect(symbols(w)).toHaveLength(15)
    expect(router.currentRoute.value.query['page']).toBeUndefined()
    expect(router.currentRoute.value.query['sort']).toBe('last')
  })
})

describe('市场统计页：URL 同步', () => {
  it('深链接 ?q=&sort=&dir=&page=&size= 还原表格状态', async () => {
    const data = gen(45)
    const { wrapper: w } = await open('/market?q=C0&sort=last&dir=desc&page=2&size=20', apiOf(() => data))
    expect((q(w, 'market-search').find('input').element as HTMLInputElement).value).toBe('C0')
    expect(q(w, 'pager-page').text()).toBe('第 2 / 3 页')
    expect(symbols(w)[0]).toBe('C025_USDT')
    expect((q(w, 'pager-size').find('select').element as HTMLSelectElement).value).toBe('20')
  })
  it('参数非法回退默认；数据到达前不冲掉深链接页码', async () => {
    const data = gen(45)
    const { wrapper: w } = await open('/market?sort=evil&dir=up&page=-3&size=7', apiOf(() => data))
    expect(q(w, 'pager-page').text()).toBe('第 1 / 3 页')
    expect(symbols(w)[0]).toBe('C001_USDT')
    const m2 = await open('/market?page=3', apiOf(() => data))
    expect(q(m2.wrapper, 'pager-page').text()).toBe('第 3 / 3 页')
    expect(m2.router.currentRoute.value.query['page']).toBe('3')
  })
  it('深链接页码越界：显示最后一页并改正 URL', async () => {
    const data = gen(45)
    const { wrapper: w, router } = await open('/market?page=99', apiOf(() => data))
    expect(q(w, 'pager-page').text()).toBe('第 3 / 3 页')
    expect(router.currentRoute.value.query['page']).toBe('3')
  })
  it('深链接页码是超过 2^53 的大数：显示最后一页并改正 URL', async () => {
    const data = gen(45)
    const { wrapper: w, router } = await open('/market?page=99999999999999999999999', apiOf(() => data))
    expect(q(w, 'pager-page').text()).toBe('第 3 / 3 页')
    expect(router.currentRoute.value.query['page']).toBe('3')
  })
  it('保留不属于表格的参数', async () => {
    const { wrapper: w, router } = await open('/market?scenario=x')
    await q(w, 'sort-last').trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.query['scenario']).toBe('x')
  })
})

describe('市场统计页：三态与具名失败', () => {
  it('加载中显示 Skeleton', async () => {
    let release!: (rows: RestTicker[]) => void
    const ticker = new Promise<RestTicker[]>((resolve) => { release = resolve })
    const api: MarketApi = { ticker: () => ticker, instruments: async () => [] }
    const { wrapper: w } = await mountApp('/market', { token: TOKEN, market: api })
    await vi.waitFor(() => expect(q(w, 'market-loading').exists()).toBe(true))
    expect(q(w, 'market-table').exists()).toBe(false)
    release([])
    await vi.waitFor(() => expect(q(w, 'market-loading').exists()).toBe(false))
  })
  it('空：具名空状态，不画汇总、不画表', async () => {
    const { wrapper: w } = await open('/market', createMockMarketApi('market-empty'))
    expect(q(w, 'market-empty').text()).toContain('没有交易对')
    expect(q(w, 'market-summary').exists()).toBe(false)
  })
  it('9001：「行情统计未部署」，没有任何数字', async () => {
    const { wrapper: w } = await open('/market', createMockMarketApi('market-9001'))
    const e = q(w, 'market-error')
    expect(e.attributes('data-problem')).toBe('not_deployed')
    expect(e.text()).toContain('行情统计未部署')
    expect(q(w, 'refresh-error').text()).toContain('行情统计未部署（9001）')
    expect(q(w, 'market-table').exists()).toBe(false)
    expect(q(w, 'market-summary').exists()).toBe(false)
  })
  it('3014：「行情接口限流」具名提示', async () => {
    const { wrapper: w } = await open('/market', createMockMarketApi('market-3014'))
    expect(q(w, 'market-error').attributes('data-problem')).toBe('rate_limited')
    expect(q(w, 'market-error').text()).toContain('行情接口限流')
    expect(q(w, 'refresh-error').text()).toContain('3014')
  })
  it('网络错误：显示原因与重试，重试成功后出表', async () => {
    let fail = true
    const api: MarketApi = {
      ticker: async () => {
        if (fail) throw new UnreachableError()
        return structuredClone(MOCK_TICKERS)
      },
      instruments: async () => structuredClone(MOCK_INSTRUMENTS),
    }
    const { wrapper: w } = await open('/market', api)
    expect(q(w, 'market-error').text()).toContain('取不到行情统计')
    expect(q(w, 'market-error').text()).toContain('后台不可达')
    fail = false
    await q(w, 'market-error').find('button').trigger('click')
    await flushPromises()
    expect(symbols(w)).toHaveLength(14)
  })
  it('刷新失败：保留旧数据、灰显、aria-hidden，标上次成功与原因', async () => {
    const { wrapper: w } = await open('/market', createMockMarketApi('market-flaky'))
    expect(q(w, 'market-content').attributes('data-stale')).toBe('false')
    const last = q(w, 'refresh-last').text()
    await q(w, 'refresh-now').trigger('click')
    await flushPromises()
    expect(q(w, 'market-content').attributes('data-stale')).toBe('true')
    expect(q(w, 'market-inner').attributes('aria-hidden')).toBe('true')
    expect(q(w, 'market-inner').attributes('inert')).toBeDefined() // 灰显区里的搜索框、排序与翻页按钮不可聚焦
    expect(symbols(w)).toHaveLength(14)
    expect(q(w, 'refresh-last').text()).toBe(last)
    expect(q(w, 'refresh-error').text()).toContain('后台不可达')
    expect(q(w, 'stale-note').exists()).toBe(true)
  })
  it('合约表取不到：按原字符串展示并提示，计价币为「—」，成交额不分栏', async () => {
    const api: MarketApi = {
      ticker: async () => structuredClone(MOCK_TICKERS),
      instruments: async () => {
        throw new UnreachableError()
      },
    }
    const { wrapper: w } = await open('/market', api)
    expect(q(w, 'no-instruments').text()).toContain('取不到合约表')
    const row = w.findAll('[data-testid="market-table"] tbody tr').find((r) => r.text().includes('BTC_USDT'))
    expect(row?.text()).toContain('65,123.45') // 原字符串，只加千分位
    const doge = w.findAll('[data-testid="market-table"] tbody tr').find((r) => r.text().includes('DOGE_USDT'))
    expect(doge?.text()).toContain('0.12000') // 不按任何精度补位或截断
    expect(doge?.find('td:nth-child(2)').text()).toBe('—') // 计价币未知
    expect(doge?.text()).not.toContain('交易中')
    expect(w.findAll('[data-testid^="sum-quote-"]')).toHaveLength(0)
    expect(q(w, 'sum-noquote').text()).toContain('11 个品种计价币未知')
  })
  it('后台给 429 的 retry_after_ms 被带进错误（供数据源退让）', async () => {
    const api: MarketApi = {
      ticker: async () => {
        throw new ApiError({ status: 429, errCode: 3014, errMsg: 'x', retry: '', retryAfterMs: '1000', requestId: 'r' })
      },
      instruments: async () => [],
    }
    const { wrapper: w } = await open('/market', api)
    expect(q(w, 'market-error').attributes('data-problem')).toBe('rate_limited')
  })
})

describe('市场统计页：英文界面', () => {
  it('切到 en 后列名与状态是英文', async () => {
    const { wrapper: w, i18n } = await open('/market')
    i18n.global.locale.value = 'en'
    await flushPromises()
    expect(q(w, 'market-table').text()).toContain('24h turnover (quote)')
    expect(q(w, 'market-table').text()).toContain('Close only')
    expect(q(w, 'pager-total').text()).toBe('14 symbols, rows 1–14')
  })
})

describe('市场统计页：持仓量（风控汇总，数值原样）', () => {
  async function openOi(scenario?: string) {
    history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
    const m = await open('/market')
    history.replaceState({}, '', '/')
    return m
  }
  const rowOf = (w: W, sym: string) => w.findAll('[data-testid="market-table"] tbody tr').find((r) => r.find('.sym').text() === sym)
  const oiCell = (w: W, sym: string) => rowOf(w, sym)?.find('td[data-label="持仓量（多／空）"]')

  it('主路径：按合约号对到交易对，原样展示；对不上的是「—」；精度不一致的不给总计', async () => {
    const { wrapper: w } = await openOi()
    expect(w.find('[data-testid="market-table"]').text()).toContain('持仓量（多／空）')
    expect(oiCell(w, 'BTC_USDT')?.find('[data-testid="oi-value"]').text()).toBe('2080000 / 2090000')
    expect(oiCell(w, 'SOL_USDT')?.find('[data-testid="oi-value"]').text()).toBe('12345.678 / 9876.5') // 带小数点的形式也原样
    expect(oiCell(w, 'SOL_BTC')?.find('[data-testid="oi-value"]').text()).toBe('90071992547409930001 / 90071992547409930000') // 超 2^53
    expect(oiCell(w, 'ETH_USDT')?.find('[data-testid="oi-mismatch"]').text()).toBe('各组精度不一致，未合计')
    expect(oiCell(w, 'ETH_USDT')?.find('[data-testid="oi-value"]').exists()).toBe(false)
    expect(oiCell(w, 'AVAX_USDT')?.text()).toBe('—') // 合约表没有合约号
    expect(oiCell(w, 'BTC_USDC')?.text()).toBe('—') // 有合约号但汇总里没有这个合约
    expect(q(w, 'oi-summary').text()).toBe('4 个合约有持仓量')
    expect(q(w, 'oi-partial').exists()).toBe(false)
    expect(q(w, 'oi-unmapped').exists()).toBe(false)
    expect(q(w, 'oi-group-2').text()).toContain('跟随者答复')
  })

  it('展开：各风控组的多／空、时刻与跟随者标记', async () => {
    const { wrapper: w } = await openOi()
    expect(q(w, 'oi-detail-BTC_USDT').exists()).toBe(false)
    await q(w, 'oi-toggle-BTC_USDT').trigger('click')
    const d = q(w, 'oi-detail-BTC_USDT')
    expect(d.find('[data-testid="oi-line-1"]').text()).toContain('多 1250000 / 空 1180000')
    expect(d.find('[data-testid="oi-line-1"]').text()).not.toContain('跟随者')
    expect(d.find('[data-testid="oi-line-2"]').text()).toContain('多 830000 / 空 910000')
    expect(d.find('[data-testid="oi-line-2"]').text()).toContain('跟随者答复')
    await q(w, 'oi-toggle-BTC_USDT').trigger('click')
    expect(q(w, 'oi-detail-BTC_USDT').exists()).toBe(false)
  })

  it('partial：徽标写明不是全量，合计只含取到的组', async () => {
    const { wrapper: w } = await openOi('oi-partial')
    expect(q(w, 'oi-partial').text()).toBe('部分风控组未取到，仅为已取到的组合计，不是全量')
    expect(oiCell(w, 'BTC_USDT')?.find('[data-testid="oi-value"]').text()).toBe('1250000 / 1180000')
    expect(q(w, 'oi-group-2').text()).toContain('暂时读不到')
  })

  it('风控暂不支持：具名 PD537，整列是「—」，行情照常', async () => {
    const { wrapper: w } = await openOi('reads-not-supported')
    expect(q(w, 'oi-summary').text()).toBe('风控暂不支持持仓量读口（PD537）')
    expect(oiCell(w, 'BTC_USDT')?.text()).toBe('—')
    expect(w.findAll('[data-testid="oi-value"]')).toHaveLength(0)
    expect(symbols(w)).toHaveLength(14)
  })

  it('其他具名状态：读不到并写明原因', async () => {
    const { wrapper: w } = await openOi('reads-unavailable')
    expect(q(w, 'oi-summary').text()).toBe('读不到（风控暂时读不到持仓量）')
    expect(oiCell(w, 'BTC_USDT')?.text()).toBe('—')
  })

  it('接口失败：具名降级加重试，行情不受影响；重试成功后出数', async () => {
    let fail = true
    history.replaceState({}, '', '/')
    const base = createMockApi(() => `mock:${'resumer'}`)
    const api = {
      ...base,
      getOpenInterest: async (s?: AbortSignal) => {
        if (fail) throw new UnreachableError()
        return base.getOpenInterest(s)
      },
    }
    const m = await mountApp('/market', { token: TOKEN, market: createMockMarketApi(null), api })
    await vi.waitFor(() => expect(m.wrapper.find('[data-testid="market-loading"]').exists()).toBe(false))
    await vi.waitFor(() => expect(q(m.wrapper, 'oi-summary').text()).toContain('读不到（'))
    expect(q(m.wrapper, 'oi-summary').text()).toContain('后台不可达')
    expect(symbols(m.wrapper)).toHaveLength(14)
    fail = false
    await q(m.wrapper, 'oi-retry').trigger('click')
    await vi.waitFor(() => expect(q(m.wrapper, 'oi-summary').text()).toBe('4 个合约有持仓量'))
  })

  it('英文界面', async () => {
    const { wrapper: w, i18n } = await openOi('oi-partial')
    i18n.global.locale.value = 'en'
    await flushPromises()
    expect(q(w, 'oi-partial').text()).toContain('Some risk groups did not answer')
    expect(q(w, 'market-table').text()).toContain('Open interest (long / short)')
  })
})
