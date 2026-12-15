// @vitest-environment jsdom
// 资产与记录包：解码、CSV、模拟后端，以及整站渲染下的四个页面（真路由、真会话，后端是 api/assetsMock.ts）。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { balanceFromWire } from '../../api/accountRead'
import { installAssetsMock } from '../../api/assetsMock'
import { fillFromWire, HISTORY_PAGE, ledgerPageFromWire, listOrderHistory, orderFromWire, rfc3339ToNs, startTimeOf } from '../../api/history'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { getPref, resetPrefsForTest } from '../../shared/prefs/prefs'
import { toCsv } from './csv'

vi.mock('./PnlChart', () => ({
  PnlChart: ({ label, points }: { label: string; points: { date: string; value: unknown }[] }) => (
    <div role="img" aria-label={label} data-unknown-days={points.filter((point) => point.value === null).map((point) => point.date).join(',')} />
  ),
}))
vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const grant = { token: 'tok-1', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }
const notThere = () => json(404, { err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })

class FakeWS {
  static all: FakeWS[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: Record<string, unknown>[] = []
  constructor(readonly url: string) { FakeWS.all.push(this) }
  send(d: string) { this.sent.push(JSON.parse(d) as Record<string, unknown>) }
  close() {}
  open() {
    this.onopen?.({})
    if (this.sent.at(-1)?.['op'] === 'login') this.onmessage?.({ data: JSON.stringify({ type: 'ack', op: 'login', req_id: 'login', data: { account: '5', expires_at: '2030-01-01T00:00:00Z' } }) })
  }
  push(f: unknown) { this.onmessage?.({ data: JSON.stringify(f) }) }
}

describe('解码与小工具', () => {
  it('rfc3339ToNs 精确到纳秒，闰年与纪元正确', () => {
    expect(rfc3339ToNs('1970-01-01T00:00:00Z')).toBe(0n)
    expect(rfc3339ToNs('2026-11-01T08:00:00.123456789Z')).toBe(1793520000123456789n)
    expect(rfc3339ToNs('2024-02-29T00:00:01.5Z')).toBe(1709164801500000000n)
    expect(() => rfc3339ToNs('2026-11-01 08:00:00')).toThrow()
  })

  it('startTimeOf：all 不带；其余是 UTC 的 Z 结尾', () => {
    expect(startTimeOf('all', 0)).toBeNull()
    expect(startTimeOf('24h', 86_400_000)).toBe('1970-01-01T00:00:00.000Z')
  })

  it('成交的 fee 为 null 保持 null，不当 0；价格保留线上位数', () => {
    const f = fillFromWire({ trade_id: '7', exch_order_id: '1', symbol: 'BTC_USDT', side: 'SIDE_BUY', price: '65123.45000', qty: '0.50000000', role: 'LIQUIDITY_TAKER', ts_ns: '1', fee: null, fee_asset: null })
    expect(f.fee).toBeNull()
    expect(f.price).toEqual({ value: 6512345000n, scale: 5 })
  })

  it('委托：未知枚举与数字价格都拒收', () => {
    const base = { exch_order_id: '1', client_order_id: 'c', symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '1.0', qty: '1.0', filled_qty: '0.0', remaining_qty: '1.0', status: 'ORDER_STATUS_NEW', err_code: 0, err_msg: '', ts_ns: '1', avg_price: null, fee: null, fee_asset: null }
    expect(orderFromWire(base).avgPrice).toBeNull()
    expect(() => orderFromWire({ ...base, status: 'WAT' })).toThrow()
    expect(() => orderFromWire({ ...base, price: 1 })).toThrow()
  })

  it('账本页：缺口与 balance_after 为 null 保留', () => {
    const p = ledgerPageFromWire({ as_of: {}, complete: false, gaps: [{}], breaks: [], next_cursor: null, entries: [{ ts: null, incarnation: '1', seq: '2', idx: '0', asset: 'USDT', account: 'funding', bucket: 'funding_available', type: 'funding', amount: '-1.5', balance_after: null, ref: {} }] })
    expect(p.complete).toBe(false)
    expect(p.gapCount).toBe(1)
    expect(p.entries[0]?.tsNs).toBeNull()
    expect(p.entries[0]?.balanceAfter).toBeNull()
  })

  it('CSV：文本列防公式注入、引号转义；数字列的负号不动', () => {
    const csv = toCsv([{ header: 'a', value: (r: string[]) => r[0] ?? '', text: true }, { header: 'n', value: (r: string[]) => r[1] ?? '' }], [['=1+1', '-5.00'], ['x,"y"', '2']])
    expect(csv).toBe("a,n\r\n'=1+1,-5.00\r\n\"x,\"\"y\"\"\",2\r\n")
  })

  it('CSV：开头是制表符、回车、空格再接公式字符的文本也防护；普通文本不动', () => {
    const col = [{ header: 'a', value: (r: string) => r, text: true }]
    const line = (v: string) => toCsv(col, [v]).split('\r\n')[1]
    expect(line('\t=1')).toBe("'\t=1")
    expect(line('\r=1')).toBe('"\'\r=1"')
    expect(line(' =1+1')).toBe("' =1+1")
    expect(line('  @SUM(A1)')).toBe("'  @SUM(A1)")
    expect(line('BTC_USDT')).toBe('BTC_USDT')
    expect(line(' ok')).toBe(' ok')
  })
})

describe('模拟后端的余额口', () => {
  it('合同口径：total = 资金账户合计 + 交易账户现金；equity = 资金账户合计 + margin_balance；缺标记价时 equity 与 margin_balance 不出现', async () => {
    const remove = installAssetsMock({ delayMs: 0, nowNs: 1_793_520_000_000_000_000n })
    const view = balanceFromWire(await (await fetch('/api/v1/balance')).json())
    remove()
    const usdt = view.assets.find((a) => a.asset === 'USDT')
    expect(usdt).toBeDefined()
    expect((usdt?.funding.total.value ?? 0n) + (usdt?.trading.walletBalance.value ?? 0n)).toBe(usdt?.total.value)
    expect((usdt?.funding.total.value ?? 0n) + (usdt?.trading.marginBalance?.value ?? 0n)).toBe(usdt?.equity?.value)
    expect(usdt?.total.value).not.toBe(usdt?.equity?.value) // 现金不含未实现盈亏，两者不同
    const btc = view.assets.find((a) => a.asset === 'BTC')
    expect(btc?.equity).toBeNull()
    expect(btc?.trading.marginBalance).toBeNull()
    expect(btc?.trading.unrealizedPnl).toBeNull()
    expect(btc?.trading.crossUsed).toBeNull()
    expect(btc?.trading.riskState).toBe('unknown')
  })

  it('历史委托逐页走到底：180 张各出现一次（含 0 号行），页尾的 0 号行顺延到下一页', async () => {
    const remove = installAssetsMock({ delayMs: 0, nowNs: 1_793_520_000_000_000_000n })
    const seen: string[] = []
    let cursor: string | null = null
    let pages = 0
    do {
      const p = await listOrderHistory('t', { symbol: 'all', status: 'all', range: 'all' }, cursor)
      expect(p.blocked).toBe(false)
      seen.push(...p.rows.map((o) => o.clientOrderId))
      cursor = p.next
      pages++
    } while (cursor !== null && pages < 10)
    remove()
    expect(new Set(seen).size).toBe(seen.length)
    expect(seen.length).toBe(180)
    expect(seen.filter((c) => c.startsWith('web-0-')).length).toBe(5)
  })
})

describe('委托翻页的 0 号行', () => {
  const wire = (id: string, i: number) => ({ exch_order_id: id, client_order_id: `c${i}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '1.0', qty: '1.0', filled_qty: '0.0', remaining_qty: '1.0', status: 'ORDER_STATUS_REJECTED', err_code: 4002, err_msg: '', ts_ns: '1', avg_price: null, fee: null, fee_asset: null })
  const reply = (rows: unknown[]) => vi.stubGlobal('fetch', vi.fn(async () => json(200, rows)))
  const filter = { symbol: 'all', status: 'all', range: 'all' as const }

  it('页尾连续的 0 号行不进本页，游标用最后一个非 0 的号', async () => {
    const rows = Array.from({ length: HISTORY_PAGE + 1 }, (_, i) => wire(i < HISTORY_PAGE - 2 ? String(900 - i) : '0', i))
    reply(rows)
    const p = await listOrderHistory('t', filter, null)
    expect(p.rows.length).toBe(HISTORY_PAGE - 2)
    expect(p.next).toBe(String(900 - (HISTORY_PAGE - 3)))
    expect(p.blocked).toBe(false)
  })

  it('整页都是 0 号行：续翻不了，blocked', async () => {
    reply(Array.from({ length: HISTORY_PAGE + 1 }, (_, i) => wire('0', i)))
    const p = await listOrderHistory('t', filter, null)
    expect(p.next).toBeNull()
    expect(p.blocked).toBe(true)
  })

  it('短页：到底了，0 号行留在本页', async () => {
    reply([wire('5', 1), wire('0', 2)])
    const p = await listOrderHistory('t', filter, null)
    expect(p.rows.length).toBe(2)
    expect(p.next).toBeNull()
  })
})

let hasCookie = true
let remove: (() => void) | null = null

beforeEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  FakeWS.all = []
  hasCookie = true
  sessionStorage.setItem('matching.user', JSON.stringify({ username: 'alpha' }))
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? 'GET'} ${url.split('?')[0]}`
    if (key === 'POST /api/v1/auth/refresh') return hasCookie ? json(200, grant) : json(401, { err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })
    if (key === 'GET /api/v1/market/instruments') return new Response(symbolsJson, { status: 200 })
    return notThere()
  }))
})
afterEach(() => {
  cleanup()
  remove?.()
  remove = null
  vi.unstubAllGlobals()
})

const start = (path: string, mock = true) => {
  if (mock) remove = installAssetsMock({ delayMs: 0 })
  window.history.replaceState(null, '', path)
  return render(<App />)
}

const pick = async (label: string, option: string) => {
  fireEvent.keyDown(screen.getByRole('combobox', { name: label }), { key: 'Enter' })
  fireEvent.click(await screen.findByRole('option', { name: option }))
}
const envelope = (code: number, retry = 'RETRY_NEVER') => ({ err_code: code, err_msg: '服务端原文', retry, retry_after_ms: '0', request_id: 'req-t', data: null })
const urlOf = (input: unknown): string => (typeof input === 'string' ? input : input instanceof URL ? input.pathname + input.search : (input as Request).url)

/** 在已装好的模拟层外再包一层：记下请求，并允许测试改写个别应答。 */
function spyFetch(override: (url: string, init: RequestInit | undefined, call: number) => Response | Promise<Response> | null) {
  const inner = window.fetch
  const calls: { url: string; method: string; key: string | null }[] = []
  window.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = urlOf(input)
    const key = new Headers(init?.headers).get('Idempotency-Key')
    calls.push({ url, method: init?.method ?? 'GET', key })
    return override(url, init, calls.length) ?? inner(input, init)
  }) as typeof fetch
  return calls
}

describe('Futures analytics', () => {
  const day = new Date(Date.now() - 86_400_000).toISOString().slice(0, 10)
  const at = `${day}T12:00:00Z`
  const covered = { state: 'partial', from: `${day}T00:00:00Z`, through: at }
  const unavailable = { state: 'unavailable', from: null, through: null }
  const pnlPage = (entries: unknown[], next: string | null = null, version = 'book-1') => json(200, {
    asset: 'USDT',
    as_of: { version, posting_through: at },
    coverage: { booked: covered, equity: unavailable, cash_flows: unavailable },
    entries,
    next_cursor: next,
  })
  const pnlRoute = (path: string) => path.startsWith('/api/v1/account/pnl?')
  const fact = (symbol: string, realized: string, fees: string) => ({ date: day, symbol, realized_pnl: realized, fees })

  it('uses the account PnL route, preserves a zero day and shows missing equity separately', async () => {
    const calls = spyFetch((path) => pnlRoute(path) ? pnlPage([fact('BTC_USDT', '0.00', '0.25')]) : null)
    start('/account/pnl')
    expect(await screen.findByRole('heading', { name: 'Futures PnL analysis' })).toBeTruthy()
    const table = await screen.findByRole('table', { name: 'Daily breakdown' })
    expect(within(table).getByText(day)).toBeTruthy()
    expect(within(table).getAllByText('0.00').length).toBe(2)
    expect(screen.getByText('Historical equity is unavailable')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '7D' }))
    await waitFor(() => expect(calls.filter((call) => pnlRoute(call.url))).toHaveLength(2))
  })

  it('shows booked funding and net in a partially covered PnL view', async () => {
    spyFetch((path) => pnlRoute(path) ? pnlPage([{
      ...fact('BTC_USDT', '2.00', '1.25'), funding_pnl: '-0.50', net_pnl: '0.25',
    }]) : null)
    start('/account/pnl')

    expect(await screen.findByRole('img', { name: 'Daily observed net PnL' })).toBeTruthy()
    const daily = screen.getByRole('table', { name: 'Daily breakdown' })
    expect(within(daily).getByRole('columnheader', { name: 'Observed funding PnL' })).toBeTruthy()
    expect(within(daily).getByRole('cell', { name: '-0.50' })).toBeTruthy()
    expect(within(daily).getAllByRole('cell', { name: '0.25' })).toHaveLength(2)
  })

  it('charts observed realized PnL without presenting it as net PnL', async () => {
    spyFetch((path) => pnlRoute(path) ? pnlPage([fact('BTC_USDT', '-1.25', '0.25')]) : null)
    start('/account/pnl')

    expect(await screen.findByRole('img', { name: 'Daily observed realized PnL' })).toBeTruthy()
    expect(screen.getByRole('img', { name: 'Cumulative observed realized PnL' })).toBeTruthy()
    expect(screen.queryByRole('img', { name: 'Daily PnL' })).toBeNull()
    expect(screen.queryByRole('img', { name: 'Cumulative PnL' })).toBeNull()
    expect(screen.getByText(/Observed settlements · Partial coverage/)).toBeTruthy()
    const summary = screen.getByLabelText('Settlement asset: USDT')
    expect(within(summary).getByText('Observed realized PnL')).toBeTruthy()
    expect(within(summary).getByText('Observed fees')).toBeTruthy()
    const contracts = screen.getByRole('table', { name: 'By contract' })
    expect(within(contracts).getByRole('columnheader', { name: 'Observed realized PnL' })).toBeTruthy()
    expect(within(contracts).getByRole('columnheader', { name: 'Observed fees' })).toBeTruthy()

    const table = screen.getByRole('table', { name: 'Daily breakdown' })
    const observed = within(table).getByRole('row', { name: new RegExp(`^${day}`) })
    expect(within(observed).getAllByText('-1.25')).toHaveLength(2)
  })

  it('leaves a gap in the cumulative chart for an unobserved day', async () => {
    const twoDaysEarlier = new Date(Date.parse(at) - 172_800_000).toISOString().slice(0, 10)
    const gap = new Date(Date.parse(at) - 86_400_000).toISOString().slice(0, 10)
    spyFetch((path) => pnlRoute(path) ? pnlPage([
      { ...fact('BTC_USDT', '1.25', '0.25'), date: twoDaysEarlier },
      fact('BTC_USDT', '2.25', '0.25'),
    ]) : null)
    start('/account/pnl')
    const chart = await screen.findByRole('img', { name: 'Cumulative observed realized PnL' })
    expect(chart.getAttribute('data-unknown-days')).toBe(gap)
  })

  it.each([
    [409, 6010, /The published snapshot changed/],
    [503, 9001, /The PnL summary is incomplete/],
  ])('keeps the range summary hidden when a later page returns %s', async (status, code, message) => {
    spyFetch((path) => {
      if (!pnlRoute(path)) return null
      return path.includes('cursor=') ? json(status, envelope(code)) : pnlPage([fact('BTC_USDT', '1.25', '0.25')], 'next')
    })
    start('/account/pnl')
    expect(await screen.findByText(message)).toBeTruthy()
    expect(screen.queryByRole('table', { name: 'Daily breakdown' })).toBeNull()
  })

  it('aborts an old PnL query when the date preset changes', async () => {
    let first: AbortSignal | null | undefined
    let reply: ((value: Response) => void) | undefined
    spyFetch((path, init) => {
      if (!pnlRoute(path)) return null
      if (first !== undefined) return pnlPage([fact('ETH_USDT', '3.00', '0.25')])
      first = init?.signal ?? null
      return new Promise((resolve) => { reply = resolve })
    })
    start('/account/pnl')
    await waitFor(() => expect(first?.aborted).toBe(false))
    fireEvent.click(screen.getByRole('button', { name: '7D' }))
    expect(await screen.findByText('ETH_USDT')).toBeTruthy()
    expect(first?.aborted).toBe(true)
    await act(async () => reply?.(pnlPage([fact('BTC_USDT', '99.00', '0.25')])))
    expect(screen.queryByText('BTC_USDT')).toBeNull()
  })

  it('discards a late PnL response from the previous trading account', async () => {
    const pending: { signal: AbortSignal | null | undefined; reply: (value: Response) => void }[] = []
    spyFetch((path, init) => {
      if (path === '/api/v1/subaccounts') return json(200, { accounts: [
        { account_id: '5', label: '', is_main: true },
        { account_id: '6', label: 'Swing', is_main: false },
      ] })
      if (path === '/api/v1/auth/refresh' && typeof init?.body === 'string' && /"account_id":"6"/.test(init.body)) {
        return json(200, { ...grant, token: 'swing-token' })
      }
      if (!pnlRoute(path)) return null
      if (new Headers(init?.headers).get('Authorization') === 'Bearer swing-token') {
        return pnlPage([fact('ETH_USDT', '3.00', '0.25')])
      }
      return new Promise((reply) => { pending.push({ signal: init?.signal, reply }) })
    })
    start('/account/pnl')
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Current account: switch trading account' }), { key: 'Enter' })
    await waitFor(() => expect(pending.some((entry) => entry.signal?.aborted === false)).toBe(true))
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: /^Swing/ }))
    expect(await screen.findByText('ETH_USDT')).toBeTruthy()
    expect(pending.every((entry) => entry.signal?.aborted === true)).toBe(true)
    await act(async () => {
      for (const entry of pending) entry.reply(pnlPage([fact('BTC_USDT', '99.00', '0.25')]))
    })
    expect(screen.queryByText('BTC_USDT')).toBeNull()
  })
})

describe('资产总览', () => {
  it('权益是资金账户合计加保证金余额，现金合计另列；切到缺标记价的币种显示「—」与提示', async () => {
    start('/assets')
    expect(await screen.findByText('Total equity')).toBeTruthy()
    expect(screen.getAllByText(/72,002\.973733/).length).toBeGreaterThan(0) // 权益
    expect(screen.getAllByText(/70,730\.684215/).length).toBeGreaterThan(0) // 现金合计（不含未实现盈亏）
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'BTC' }), { button: 0 })
    expect(await screen.findByText(/missing its mark price/)).toBeTruthy()
    expect(screen.queryByText(/1\.21838000/)).toBeNull() // 缺标记价时权益不出现，不拿别的数顶替
    expect(screen.getAllByText('Mark price missing').length).toBeGreaterThan(0)
  })

  it('已用保证金缺失时显示「—」，不换成仓位保证金', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'BTC' }), { button: 0 })
    const dt = await screen.findByText('Margin in use')
    expect(dt.nextElementSibling?.textContent).toBe('—')
  })

  it('隐藏金额：按钮文字固定、用 aria-pressed；圆点给读屏「已隐藏」；偏好写进白名单键', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    const btn = screen.getByRole('button', { name: 'Hide amounts' })
    expect(btn.getAttribute('aria-pressed')).toBe('false')
    fireEvent.click(btn)
    expect(getPref('hideAmounts')).toBe(true)
    expect(screen.getByRole('button', { name: 'Hide amounts' }).getAttribute('aria-pressed')).toBe('true')
    expect(screen.queryByText(/72,002\.973733/)).toBeNull()
    expect(screen.getAllByRole('img', { name: 'Hidden' }).length).toBeGreaterThan(3)
  })

  it('隐藏零余额：勾上之后零余额的币种行消失，偏好写进白名单键', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    const table = screen.getByRole('table', { name: 'Balances by asset' })
    expect(within(table).getByText('DOGE')).toBeTruthy() // 只有 0.0021 的资金账户余额：不算零
    fireEvent.click(screen.getByRole('checkbox', { name: 'Hide zero balances' }))
    expect(getPref('hideSmallBalances')).toBe(true)
    expect(within(table).getByText('USDT')).toBeTruthy()
  })

  it('划转：超额在本地拦下；合法金额成功后余额变化，并带读后写水位重取', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    const calls = spyFetch(() => null)
    fireEvent.click(screen.getAllByRole('button', { name: 'Transfer' })[0] as HTMLElement)
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '99999' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' }))
    expect(await within(dialog).findByText('More than the transferable amount')).toBeTruthy()
    expect(calls.filter((c) => c.method === 'POST').length).toBe(0)
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '1000' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    await waitFor(() => expect(screen.getAllByText(/17,420\.500000/).length).toBeGreaterThan(0))
    expect(calls.some((c) => /\/balance\?min_acct_seq=\d+&min_acct_incarnation=1$/.test(c.url))).toBe(true)
  })

  it('划转连点只发一次；失败后重试用同一个幂等键，改了金额换新键', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    let posts = 0
    const calls = spyFetch((url, init) => {
      if (init?.method === 'POST' && url.endsWith('/transfer')) {
        posts += 1
        if (posts === 1) return json(503, envelope(9003, 'RETRY_BACKOFF'))
      }
      return null
    })
    fireEvent.click(screen.getAllByRole('button', { name: 'Transfer' })[0] as HTMLElement)
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '100' } })
    const submit = within(dialog).getByRole('button', { name: 'Confirm transfer' })
    fireEvent.click(submit)
    fireEvent.click(submit) // 连点
    await within(dialog).findByRole('alert')
    const sent = () => calls.filter((c) => c.method === 'POST')
    expect(sent().length).toBe(1)
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' })) // 同一份内容重试
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(sent().length).toBe(2)
    expect(sent()[1]?.key).toBe(sent()[0]?.key)
    expect(sent()[0]?.key).toBeTruthy()
  })

  it('划转改了金额换新键', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    let posts = 0
    const calls = spyFetch((url, init) => {
      if (init?.method === 'POST' && url.endsWith('/transfer')) {
        posts += 1
        if (posts === 1) return json(503, envelope(9003, 'RETRY_BACKOFF'))
      }
      return null
    })
    fireEvent.click(screen.getAllByRole('button', { name: 'Transfer' })[0] as HTMLElement)
    const dialog = await screen.findByRole('dialog')
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '100' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' }))
    await within(dialog).findByRole('alert')
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '101' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    const sent = calls.filter((c) => c.method === 'POST')
    expect(sent[1]?.key).not.toBe(sent[0]?.key)
  })

  it.each([
    ['in', 3001, 'Not enough transferable balance'],
    ['in', 3002, 'total transfer limit is exceeded'],
    ['out', 3002, 'still on record'],
    ['out', 9003, 'unable to value it right now'],
    ['in', 1001, 'per-transfer limit'],
  ] as const)('划转被拒：方向 %s、错误码 %s 给本站文案，不显示服务端原文', async (direction, code, text) => {
    start('/assets')
    await screen.findByText('Total equity')
    spyFetch((url, init) => (init?.method === 'POST' && /\/transfer(-out)?$/.test(url) ? json(422, envelope(code)) : null))
    fireEvent.click(screen.getAllByRole('button', { name: 'Transfer' })[0] as HTMLElement)
    const dialog = await screen.findByRole('dialog')
    if (direction === 'out') fireEvent.click(within(dialog).getByRole('button', { name: 'Swap direction' }))
    fireEvent.change(within(dialog).getByLabelText('Amount'), { target: { value: '1' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm transfer' }))
    const alert = await within(dialog).findByRole('alert')
    expect(alert.textContent).toContain(text)
    expect(alert.textContent).not.toContain('服务端原文') // 详情默认收起
  })

  it('account 频道：(incarnation, acct_seq) 比新旧；代号变大的帧即使 acct_seq 更小也收；旧代号丢弃；resync 无条件替换', async () => {
    start('/assets')
    await screen.findByText('Total equity')
    const ws = FakeWS.all.find((w) => w.sent.some((m) => m['op'] === 'login')) ?? FakeWS.all[0]
    expect(ws).toBeDefined()
    ws?.open()
    const wire = await (await fetch('/api/v1/balance')).json() as { assets: { asset: string; total: string; equity?: string }[] }
    const frame = (type: string, incarnation: string, seq: string, equity: string) => ({
      channel: 'account', type, seq,
      data: { ...wire, incarnation, acct_seq: seq, assets: wire.assets.map((a) => (a.asset === 'USDT' ? { ...a, equity } : a)) },
    })
    const shown = (n: string) => screen.queryAllByText(new RegExp(n.replace('.', '\\.'))).length > 0
    ws?.push(frame('update', '1', '500', '12345.000000'))
    await waitFor(() => expect(shown('12,345.000000')).toBe(true))
    ws?.push(frame('update', '1', '10', '99999.000000')) // 同代号、更旧：丢弃
    expect(shown('99,999.000000')).toBe(false)
    ws?.push(frame('update', '2', '3', '22222.000000')) // 代号变大、acct_seq 更小：以代号为准，收下
    await waitFor(() => expect(shown('22,222.000000')).toBe(true))
    ws?.push(frame('update', '1', '9000', '88888.000000')) // 旧代号：丢弃，即使 acct_seq 很大
    expect(shown('88,888.000000')).toBe(false)
    ws?.push(frame('resync', '2', '1', '33333.000000')) // resync：无条件整体替换，哪怕 acct_seq 更旧
    await waitFor(() => expect(shown('33,333.000000')).toBe(true))
  })

  it('本环境没开 accounts：显示「未开启」而不是报错', async () => {
    start('/assets', false)
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    expect(screen.queryByTestId('state-error')).toBeNull()
  })
})

describe('记录页', () => {
  it('shows a market order label alongside its actual average fill price', async () => {
    spyFetch((path) => path.startsWith('/api/v1/orders?') ? json(200, [{
      exch_order_id: '8', client_order_id: 'market-1', symbol: 'BTC_USDT', side: 'SIDE_BUY',
      type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: '0.00000',
      qty: '0.02000000', filled_qty: '0.01000000', remaining_qty: '0.00000000',
      status: 'ORDER_STATUS_CANCELED', err_code: 0, err_msg: '', ts_ns: '1793520000123456789',
      avg_price: '65001.50000', fee: null, fee_asset: null,
    }]) : null)
    start('/history/orders', false)
    const table = await screen.findByRole('table', { name: 'Order history' })
    expect(await within(table).findByRole('cell', { name: 'Market' })).toBeTruthy()
    expect(within(table).getByRole('cell', { name: '65001.50000' })).toBeTruthy()
  })

  it('历史委托：能翻页再翻回；按状态筛选发给服务端', async () => {
    start('/history/orders')
    const table = await screen.findByRole('table', { name: 'Order history' })
    await waitFor(() => expect(within(table).getAllByRole('row').length).toBeGreaterThan(10))
    const calls = spyFetch(() => null)
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    await waitFor(() => expect(screen.getByText('Page 2')).toBeTruthy())
    expect(calls.some((c) => /before_id=\d+/.test(c.url))).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Previous page' }))
    await waitFor(() => expect(screen.getByText('Page 1')).toBeTruthy())
    await pick('Status', 'Open')
    await waitFor(() => expect(calls.some((c) => c.url.includes('status=open'))).toBe(true))
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Order history' })).getAllByRole('row').length).toBe(4)) // 表头 + 3 张未了结
    expect(within(screen.getByRole('table', { name: 'Order history' })).queryByText('Canceled')).toBeNull()
  })

  it('游标失效（6010）：三个记录页都回到第一页', async () => {
    for (const [path, name, next] of [['/history/orders', 'Order history', /before_id=/], ['/history/fills', 'Trade history', /before_id=/], ['/history/ledger', 'Ledger', /cursor=/]] as const) {
      start(path)
      await screen.findByRole('table', { name })
      await waitFor(() => expect((screen.getByRole('button', { name: 'Next page' }) as HTMLButtonElement).disabled).toBe(false))
      let failed = false
      spyFetch((url) => {
        if (!failed && next.test(url)) {
          failed = true
          return json(409, envelope(6010, 'RETRY_AFTER_OWN_ACTION'))
        }
        return null
      })
      fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
      await waitFor(() => expect(failed).toBe(true))
      await waitFor(() => expect(screen.getByText('Page 1')).toBeTruthy())
      await waitFor(() => expect(within(screen.getByRole('table', { name })).getAllByRole('row').length).toBeGreaterThan(5))
      cleanup()
      remove?.()
      remove = null
    }
  })

  it('历史成交：含手续费列；成交额按结算资产精度；翻页游标是上一页第一行（页内最旧一行）的 trade_id', async () => {
    start('/history/fills')
    const table = await screen.findByRole('table', { name: 'Trade history' })
    await waitFor(() => expect(within(table).getAllByRole('row').length).toBeGreaterThan(5))
    expect(within(table).getByRole('columnheader', { name: 'Fee' })).toBeTruthy()
    const rowsOf = () => within(screen.getByRole('table', { name: 'Trade history' })).getAllByRole('row').slice(1)
    const lastId = (rowsOf().at(-1)?.lastElementChild as HTMLElement).textContent // 本页最后一行 = 页内最旧 = 接口页内第一行
    // 成交额：手续费是 6 位的 USDT，成交额也按 6 位显示
    expect(within(rowsOf()[0] as HTMLElement).getAllByRole('cell')[5]?.textContent).toMatch(/\.\d{6}$/)
    const calls = spyFetch(() => null)
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    await waitFor(() => expect(calls.some((c) => c.url.includes(`before_id=${lastId}`))).toBe(true))
  })

  it('成交方向筛选只作用在本页并给说明', async () => {
    start('/history/fills')
    await screen.findByRole('table', { name: 'Trade history' })
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Trade history' })).getAllByRole('row').length).toBeGreaterThan(5))
    await pick('Side', 'Sell')
    expect(await screen.findByText(/side filter only applies to the page currently loaded/)).toBeTruthy()
    const rows = within(screen.getByRole('table', { name: 'Trade history' })).getAllByRole('row').slice(1)
    expect(rows.length).toBeGreaterThan(0)
    expect(rows.every((r) => within(r).queryByText('Sell') !== null && within(r).queryByText('Buy') === null)).toBe(true)
  })

  it('账本：缺口页提示不完整', async () => {
    start('/history/ledger')
    const next = () => screen.getByRole('button', { name: 'Next page' }) as HTMLButtonElement
    // 模拟数据里第 120–129 行余额未知（每页 50 行，在第 3 页）
    for (let page = 1; page < 3; page++) {
      await waitFor(() => expect(screen.getByText(`Page ${page}`) && !next().disabled).toBe(true))
      fireEvent.click(next())
    }
    expect(await screen.findByText(/ledger has gaps/)).toBeTruthy()
  })

  it('账本：类型筛选只作用于本页，并写明；资金费另有说明', async () => {
    start('/history/ledger')
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Ledger' })).getAllByRole('row').length).toBeGreaterThan(5))
    await pick('Type', 'Transfer')
    expect(await screen.findByText(/type filter only applies to the page currently loaded/)).toBeTruthy()
    await pick('Type', 'Funding')
    expect(await screen.findByText(/API has no type filter/)).toBeTruthy()
    const rows = within(screen.getByRole('table', { name: 'Ledger' })).getAllByRole('row').slice(1)
    expect(rows.length).toBeGreaterThan(0)
    expect(rows.every((r) => within(r).queryByText('Funding') !== null)).toBe(true)
  })

  it('账本：先发的请求后到，不能抹掉后发请求的「本时段账本有缺失」提示', async () => {
    const pending: { url: string; resolve: (r: Response) => void }[] = []
    vi.stubGlobal('fetch', vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = urlOf(input)
      if (url.startsWith('/api/v1/ledger')) return new Promise<Response>((resolve) => pending.push({ url, resolve }))
      if (url.startsWith('/api/v1/market/instruments')) return Promise.resolve(new Response(symbolsJson, { status: 200 }))
      if (init?.method === 'POST' && url.endsWith('/auth/refresh')) return Promise.resolve(json(200, grant))
      return Promise.resolve(notThere())
    }))
    const page = (complete: boolean) => json(200, { as_of: { incarnation: '1', seq: '9', through_ns: null }, complete, gaps: complete ? [] : [{ incarnation: '1', from_seq: '1', to_seq: '2' }], breaks: [], next_cursor: null, entries: [{ ts: '2026-11-01T08:00:00.000000000Z', incarnation: '1', seq: '9', idx: '0', asset: 'USDT', account: 'funding', bucket: 'funding_available', type: 'deposit', amount: '1.000000', balance_after: '1.000000', ref: { type: 'op', id: 'a'.repeat(32), order_id: null } }] })
    start('/history/ledger', false)
    await waitFor(() => expect(pending.length).toBe(1)) // 请求 A（近 30 天）
    await pick('Time range', 'All time')
    await waitFor(() => expect(pending.length).toBe(2)) // 请求 B（全部时间）
    pending[1]?.resolve(page(false))
    expect(await screen.findByText(/ledger has gaps/)).toBeTruthy()
    pending[0]?.resolve(page(true)) // 迟到的旧应答
    await new Promise((r) => setTimeout(r, 20))
    expect(screen.getByText(/ledger has gaps/)).toBeTruthy()
  })

  it('没开 ledger：账本区显示未开启，同页的标题与筛选不受影响', async () => {
    start('/history/ledger', false)
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    expect(screen.getByRole('heading', { level: 1, name: 'Ledger' })).toBeTruthy()
    expect(screen.getByRole('combobox', { name: 'Time range' })).toBeTruthy()
  })

  it('空结果：说明没有符合的记录、可重设筛选，导出按钮禁用', async () => {
    start('/history/ledger')
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Ledger' })).getAllByRole('row').length).toBeGreaterThan(5))
    await pick('Asset', 'DOGE') // 模拟数据里 DOGE 没有流水
    expect(await screen.findByText('No records match these filters')).toBeTruthy()
    expect((screen.getByRole('button', { name: 'Export CSV' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getAllByRole('button', { name: 'Reset filters' })[0] as HTMLElement)
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Ledger' })).getAllByRole('row').length).toBeGreaterThan(5))
  })

  it('导出：只导出当前这一页，下载一个 CSV', async () => {
    start('/history/orders')
    await waitFor(() => expect(within(screen.getByRole('table', { name: 'Order history' })).getAllByRole('row').length).toBeGreaterThan(10))
    const blobs: Blob[] = []
    URL.createObjectURL = (b: Blob | MediaSource) => { blobs.push(b as Blob); return 'blob:x' }
    URL.revokeObjectURL = () => undefined
    fireEvent.click(screen.getByRole('button', { name: 'Export CSV' }))
    expect(blobs.length).toBe(1)
    const text = await blobs[0]?.text()
    expect(text?.split('\r\n').length).toBe(1 + HISTORY_PAGE + 1) // 表头 + 一页 + 结尾空串
  })
})

describe('中间宽度：按容器宽度藏次要列、再窄改卡片，不出现被裁到看不见的列', () => {
  let boxWidth = 0
  const observers: { cb: (e: { contentRect: { width: number } }[]) => void }[] = []
  const realRect = HTMLElement.prototype.getBoundingClientRect
  beforeEach(() => {
    observers.length = 0
    vi.stubGlobal('ResizeObserver', class {
      cb: (e: { contentRect: { width: number } }[]) => void
      constructor(cb: (e: { contentRect: { width: number } }[]) => void) { this.cb = cb; observers.push(this) }
      observe() {}
      unobserve() {}
      disconnect() {}
    })
    HTMLElement.prototype.getBoundingClientRect = function (this: HTMLElement) {
      return this.classList.contains('as-measure') ? ({ width: boxWidth, height: 0, top: 0, left: 0, right: boxWidth, bottom: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect) : realRect.call(this)
    }
  })
  afterEach(() => { HTMLElement.prototype.getBoundingClientRect = realRect })
  const resize = (w: number) => {
    boxWidth = w
    act(() => { for (const o of observers) o.cb([{ contentRect: { width: w } }]) })
  }
  const heads = (name: string) => within(screen.getByRole('table', { name })).getAllByRole('columnheader').map((h) => (h.textContent ?? '').replace(/ \(UTC.*\)$/, ''))

  it('历史委托：核心列一直在，手续费、已成交、均价、编号随宽度依次出现；窄到 640 以下是卡片', async () => {
    boxWidth = 1100
    start('/history/orders')
    await screen.findByRole('table', { name: 'Order history' })
    expect(heads('Order history')).toEqual(['Created', 'Contract', 'Side', 'Price', 'Quantity', 'Filled', 'Avg. price', 'Fee', 'Status', 'Order ID'])
    resize(900)
    expect(heads('Order history')).toEqual(['Created', 'Contract', 'Side', 'Price', 'Quantity', 'Filled', 'Fee', 'Status'])
    resize(800)
    expect(heads('Order history')).toEqual(['Created', 'Contract', 'Side', 'Price', 'Quantity', 'Fee', 'Status'])
    resize(700)
    expect(heads('Order history')).toEqual(['Created', 'Contract', 'Side', 'Price', 'Quantity', 'Status'])
    resize(600)
    await waitFor(() => expect(screen.queryByRole('table', { name: 'Order history' })).toBeNull())
    expect(screen.getByRole('list', { name: 'Order history' })).toBeTruthy()
  })

  it('历史成交：宽度够时十列都在；放不下的先藏编号与角色', async () => {
    boxWidth = 1100
    start('/history/fills')
    await screen.findByRole('table', { name: 'Trade history' })
    expect(heads('Trade history').length).toBe(10)
    resize(700)
    expect(heads('Trade history')).toEqual(['Time', 'Contract', 'Side', 'Price', 'Quantity', 'Fee'])
    resize(500)
    await waitFor(() => expect(screen.getByRole('list', { name: 'Trade history' })).toBeTruthy())
  })

  it('账本与资产余额表同样按宽度取舍', async () => {
    boxWidth = 900
    start('/history/ledger')
    await screen.findByRole('table', { name: 'Ledger' })
    expect(heads('Ledger')).toContain('Account')
    resize(650)
    expect(heads('Ledger')).not.toContain('Account')
    expect(heads('Ledger')).toContain('Balance after')
    resize(500)
    await waitFor(() => expect(screen.getByRole('list', { name: 'Ledger' })).toBeTruthy())
    cleanup()
    remove?.()
    remove = null
    boxWidth = 900
    start('/assets')
    await screen.findByRole('table', { name: 'Balances by asset' })
    expect(heads('Balances by asset')).toContain('Frozen')
    resize(700)
    expect(heads('Balances by asset')).not.toContain('Frozen')
    expect(heads('Balances by asset')).toContain('Equity')
  })
})
