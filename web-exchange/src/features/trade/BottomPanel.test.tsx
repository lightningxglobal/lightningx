// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { positionsFromWire } from '../../api/accountRead'
import { riskParamsFromWire } from '../../api/riskParams'
import { ApiError } from '../../api/client'
import { markCapability, resetCapabilitiesForTest } from '../../shared/errors/capability'
import type { Fill, OrderView } from '../../api/types'
import { BottomPanel, StatusTag } from './BottomPanel'
import { TradeDataContext } from './tradeData'
import { BTC, UNAVAILABLE, bareData, orderRow, positionsView, positionsWire, riskParamsWire, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'

const placeOrder = vi.fn()
const cancelOrder = vi.fn()
const cancelAllOrders = vi.fn()
const adjustIsolatedMargin = vi.fn()
vi.mock('../../api/trading', () => ({
  cancelOrder: (...a: unknown[]) => cancelOrder(...a) as unknown,
  cancelAllOrders: (...a: unknown[]) => cancelAllOrders(...a) as unknown,
  adjustIsolatedMargin: (...a: unknown[]) => adjustIsolatedMargin(...a) as unknown,
  placeOrder: (...a: unknown[]) => placeOrder(...a) as unknown, setLeverage: vi.fn(), setMarginMode: vi.fn(),
}))
const queryClosedOrdersPage = vi.fn()
const { queryClosedOrdersPage: queryClosedOrdersPageReal } = await vi.importActual<typeof import('../../api/orders')>('../../api/orders')
const queryFills = vi.fn()
const lookupOrderById = vi.fn()
vi.mock('../../api/orders', async (orig) => ({
  ...(await orig<typeof import('../../api/orders')>()),
  queryClosedOrdersPage: (...a: unknown[]) => queryClosedOrdersPage(...a) as unknown,
  queryFills: (...a: unknown[]) => queryFills(...a) as unknown,
  lookupOrderById: (...a: unknown[]) => lookupOrderById(...a) as unknown,
}))
let platform: 'RUNNING' | 'PAUSED' | 'UNKNOWN' = 'RUNNING'
vi.mock('../../app/streams/Platform', () => ({ usePlatformStatus: () => platform }))
vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ authLost: vi.fn() }) }))

beforeEach(() => {
  for (const m of [cancelOrder, cancelAllOrders, queryClosedOrdersPage, queryFills, lookupOrderById]) m.mockReset()
  cancelOrder.mockResolvedValue({ exchOrderId: 3n, clientOrderId: 'c3' })
  queryClosedOrdersPage.mockResolvedValue({ rows: [], next: null })
  queryFills.mockResolvedValue([])
  platform = 'RUNNING'
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const tab = (name: RegExp) => screen.getByRole('tab', { name })
const open = (name: RegExp) => fireEvent.mouseDown(tab(name), { button: 0 })

describe('position history', () => {
  it('restarts from the first page when the server rejects an expired cursor', async () => {
    const fetcher = vi.fn(async (input: string) => {
      const cursor = new URL(input, 'https://exchange.test').searchParams.get('cursor')
      return cursor === null ? Response.json({
        coverage: { state: 'complete', from: null, through: null }, next_cursor: 'old', entries: [],
      }) : Response.json({ err_code: 6010, err_msg: 'invalid cursor', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'cursor', data: null }, { status: 422 })
    })
    vi.stubGlobal('fetch', fetcher)
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Position history/i)
    await screen.findByText('No closed positions in this period')
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(3))
    expect(new URL(fetcher.mock.calls[2]![0], 'https://exchange.test').searchParams.has('cursor')).toBe(false)
  })

  it('shows verified closed positions and uses the server cursor for older entries', async () => {
    const fetcher = vi.fn(async (input: string) => {
      const url = new URL(input, 'https://exchange.test')
      expect(url.pathname).toBe('/api/v1/positions/history')
      expect(url.searchParams.get('symbol')).toBe('BTC_USDT')
      const nextPage = url.searchParams.has('cursor')
      const entry = {
        position_id: 'closed-12', symbol: 'BTC_USDT', settle_asset: 'USDT', side: 'LONG',
        opened_at: null, closed_at: '2026-12-08T11:00:00Z', quantity: '0.010',
        entry_price: null, exit_price: '45000.10', realized_pnl: '1.00', fees: '0.02',
        funding_pnl: null, net_pnl: null, close_kind: 'liquidation', partial: true,
      }
      return Response.json({
        coverage: { state: 'partial', from: null, through: '2026-12-08T12:00:00Z' },
        entries: nextPage ? [] : [entry],
        next_cursor: nextPage ? null : '+/=older',
      })
    })
    vi.stubGlobal('fetch', fetcher)
    renderTrade(<BottomPanel sym={BTC} />)
    expect(fetcher).not.toHaveBeenCalled()
    open(/Position history/i)
    expect(await screen.findByText('Liquidation')).toBeTruthy()
    expect(screen.getByText('Partial history')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    expect(await screen.findByText('No verified position entries for this period')).toBeTruthy()
    expect(new URL(fetcher.mock.calls[1]![0], 'https://exchange.test').searchParams.get('cursor')).toBe('+/=older')
  })
})

describe('order status badge', () => {
  it('says the status in words for every state', () => {
    for (const [s, text] of [['ORDER_STATUS_NEW', 'Open'], ['ORDER_STATUS_PARTIALLY_FILLED', 'Partially filled'], ['ORDER_STATUS_FILLED', 'Filled'], ['ORDER_STATUS_CANCELED', 'Cancelled'], ['ORDER_STATUS_REJECTED', 'Rejected']] as const) {
      const { unmount } = renderTrade(<StatusTag status={s} />)
      expect(screen.getByText(text)).toBeTruthy()
      unmount()
    }
  })
})

describe('accepted orders from the REST list', () => {
  it('shows an ACCEPTED (risk-checked, matcher not yet reported) order as open with a cancel button', () => {
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(7n, { status: 'ORDER_STATUS_ACCEPTED' })]) }))
    expect(screen.getByText('Received')).toBeTruthy()
    expect(screen.getAllByRole('button', { name: 'Cancel' })).toHaveLength(1)
  })
})

describe('open orders', () => {
  const ms = (text: string | undefined) => expect(text).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.123$/)
  it('open orders show the time to the millisecond (truncated)', () => {
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n, { tsNs: 1_795_495_796_123_999_999n })]) }))
    ms(screen.getAllByRole('time')[0]?.textContent)
  })

  it('labels market orders in open and closed history and leaves actual trade prices visible', async () => {
    const market = orderRow(8n, { type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: 0n })
    queryClosedOrdersPage.mockResolvedValue({ rows: [{ ...market, status: 'ORDER_STATUS_CANCELED' }], next: null })
    queryFills.mockResolvedValue([{
      tradeId: 9n, exchOrderId: 8n, symbol: 'BTC_USDT', side: 'SIDE_BUY', price: 6500150000n,
      qty: 1000000n, role: 'LIQUIDITY_TAKER', tsNs: market.tsNs,
    } satisfies Fill])
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([market]) }))
    expect(screen.getByRole('cell', { name: 'Market' })).toBeTruthy()
    open(/Order history/)
    expect(await screen.findByRole('cell', { name: 'Market' })).toBeTruthy()
    open(/Trades/)
    expect(await screen.findByRole('cell', { name: '65001.50000' })).toBeTruthy()
  })

  it('order history shows ms, and an order with id 0 (rejected by risk, never numbered) shows a dash', async () => {
    queryClosedOrdersPage.mockResolvedValue({ rows: [orderRow(0n, { status: 'ORDER_STATUS_REJECTED', errCode: 3001, tsNs: 1_795_495_796_123_000_000n })], next: null })
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Order history/)
    await waitFor(() => expect(screen.getAllByRole('time').length).toBeGreaterThan(0))
    ms(screen.getAllByRole('time')[0]?.textContent)
    expect(screen.getAllByRole('row')[1]?.querySelector('td')?.textContent).toBe('—')
  })

  it('catches up an open history after a server rejection without an order stream event', async () => {
    queryClosedOrdersPage.mockResolvedValue({ rows: [], next: null })
    function HistoryHost() {
      const [rejected, setRejected] = useState(false)
      const data = rejected ? tradeData({ latestRejection: { clientOrderId: 'rejected', observedAt: Date.now() } }) : tradeData()
      return (
        <TradeDataContext.Provider value={data}>
          <button onClick={() => setRejected(true)}>Record server result</button>
          <BottomPanel sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<HistoryHost />)
    open(/Order history/)
    await waitFor(() => expect(queryClosedOrdersPage).toHaveBeenCalledTimes(1))
    queryClosedOrdersPage.mockResolvedValueOnce({ rows: [], next: null }).mockResolvedValue({ rows: [orderRow(0n, { clientOrderId: 'rejected', status: 'ORDER_STATUS_REJECTED', errCode: 3001 })], next: null })
    fireEvent.click(screen.getByRole('button', { name: 'Record server result' }))
    expect(await screen.findByText(/There is not enough margin or balance/)).toBeTruthy()
    expect(queryClosedOrdersPage).toHaveBeenCalledTimes(3)
  })

  it('own trades show ms', async () => {
    queryFills.mockResolvedValue([{ tradeId: 1n, exchOrderId: 3n, symbol: 'BTC_USDT', side: 'SIDE_BUY', price: 6500000000n, qty: 100000000n, role: 'LIQUIDITY_TAKER', tsNs: 1_795_495_796_123_456_789n } satisfies Fill])
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Trades/)
    await waitFor(() => expect(screen.getAllByRole('time').length).toBeGreaterThan(0))
    ms(screen.getAllByRole('time')[0]?.textContent)
  })

  it('lists this contract\'s open orders with a count, side text and a cancel button per open order', () => {
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n), orderRow(4n, { side: 'SIDE_SELL', status: 'ORDER_STATUS_PARTIALLY_FILLED', filledQty: 50000000n })]) }))
    expect(tab(/Open orders/).textContent).toContain('2')
    expect(screen.getAllByRole('button', { name: 'Cancel' })).toHaveLength(2)
    expect(screen.getByText('Buy')).toBeTruthy()
    expect(screen.getByText('Sell')).toBeTruthy()
    expect(screen.getByText('Partially filled')).toBeTruthy()
    expect(screen.getAllByText('65000.00000')).toHaveLength(2)
  })

  it('cancelling one order: the button is busy at once, the request is sent once, then the list reloads and a toast says so', async () => {
    let release: () => void = () => undefined
    cancelOrder.mockReturnValue(new Promise((r) => { release = () => r({ exchOrderId: 3n, clientOrderId: 'c3' }) }))
    const data = tradeData({ openOrders: remote([orderRow(3n)]) })
    renderTrade(<BottomPanel sym={BTC} />, data)
    const btn = screen.getByRole('button', { name: 'Cancel' })
    fireEvent.click(btn)
    expect(btn.getAttribute('aria-busy')).toBe('true')
    fireEvent.click(btn)
    expect(cancelOrder).toHaveBeenCalledTimes(1)
    expect(cancelOrder).toHaveBeenCalledWith('tok-1', 3n)
    await act(async () => release())
    expect(await screen.findByText('Cancel request accepted')).toBeTruthy()
    expect(screen.queryByText('Order cancelled')).toBeNull()
    expect(data.openOrders.reload).toHaveBeenCalled()
  })

  it('a failed cancel is reported with the site copy, never the server text', async () => {
    cancelOrder.mockRejectedValue(new ApiError(404, { errCode: 1017, errMsg: '委托不存在', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n)]) }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(await screen.findByText('Could not cancel order 3')).toBeTruthy()
    expect(document.body.textContent).not.toContain('委托不存在')
  })

  it('does not mark a cancel as pending when the session renewed before sending it', async () => {
    cancelOrder.mockRejectedValue(new ApiError(0, null, 'Session renewed', 'session-renewed'))
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n)]) }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(await screen.findByText('Could not cancel order 3')).toBeTruthy()
    expect(screen.queryByText('Cancel result pending for order 3')).toBeNull()
  })

  it('keeps the exact cancel status lookup after the open row disappears', async () => {
    function Host() {
      const [showRow, setShowRow] = useState(true)
      return (
        <TradeDataContext.Provider value={tradeData({ openOrders: remote(showRow ? [orderRow(3n)] : []) })}>
          <button onClick={() => setShowRow(false)}>Remove open row</button>
          <BottomPanel sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    lookupOrderById.mockRejectedValueOnce(new ApiError(409, { errCode: 6012, errMsg: '', retry: 'RETRY_AFTER_WAIT', retryAfterMs: 0n, requestId: 'r' }, 'pending'))
      .mockResolvedValueOnce(orderRow(3n))
      .mockResolvedValueOnce(orderRow(4n, { status: 'ORDER_STATUS_CANCELED' }))
      .mockResolvedValueOnce(orderRow(3n, { symbol: 'ETH_USDT', status: 'ORDER_STATUS_CANCELED' }))
      .mockResolvedValueOnce(orderRow(3n, { status: 'ORDER_STATUS_FILLED' }))
    renderTrade(<Host />)
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    const check = () => screen.getByRole('button', { name: 'Check status of order 3' }) as HTMLButtonElement
    await screen.findByRole('button', { name: 'Check status of order 3' })
    expect((screen.getByRole('button', { name: 'Cancel' }) as HTMLButtonElement).disabled).toBe(true)
    expect((screen.getByRole('button', { name: 'Cancel all' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Remove open row' }))
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
    for (let i = 1; i <= 4; i++) {
      await act(async () => { fireEvent.click(check()) })
      expect(lookupOrderById).toHaveBeenCalledTimes(i)
      expect(check().disabled).toBe(false)
    }
    await act(async () => { fireEvent.click(check()) })
    expect(lookupOrderById).toHaveBeenNthCalledWith(5, 'tok-1', 3n)
    expect(await screen.findByText('Order 3: Filled')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Check status of order 3' })).toBeNull()
    expect(cancelOrder).toHaveBeenCalledTimes(1)
    expect(cancelAllOrders).not.toHaveBeenCalled()
  })

  it('keeps an ambiguous cancel read-only and discards its late lookup on account switch', async () => {
    const original = tradeData({ openOrders: remote([orderRow(3n)]) })
    const next = tradeData({ token: 'tok-2', openOrders: remote([orderRow(4n)]) })
    cancelOrder.mockRejectedValueOnce(new ApiError(503, { errCode: 9001, errMsg: '', retry: 'RETRY_AFTER_WAIT', retryAfterMs: 0n, requestId: 'r' }, 'pending'))
    let completeLookup: (order: OrderView) => void = () => undefined
    lookupOrderById.mockReturnValueOnce(new Promise((resolve) => { completeLookup = resolve }))
    function Host() {
      const [account, setAccount] = useState(original)
      return (
        <TradeDataContext.Provider value={account}>
          <button onClick={() => setAccount(next)}>Switch account</button>
          <BottomPanel key={account.token} sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Host />)
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Check status of order 3' }))
    expect(lookupOrderById).toHaveBeenCalledWith('tok-1', 3n)
    fireEvent.click(screen.getByRole('button', { name: 'Switch account' }))
    await act(async () => { completeLookup(orderRow(3n, { status: 'ORDER_STATUS_CANCELED' })) })
    expect(screen.queryByRole('button', { name: 'Check status of order 3' })).toBeNull()
    expect(screen.queryByText('Order 3: Cancelled')).toBeNull()
    expect(original.openOrders.reload).toHaveBeenCalledTimes(1)
    expect(next.openOrders.reload).not.toHaveBeenCalled()
  })

  it('cancel all always asks first, names the consequence, then cancels this contract only', async () => {
    cancelAllOrders.mockResolvedValue({ accepted: 2n, skipped: 0n, failed: 0n, more: true, firstErrorCode: null, unconfirmed: [] })
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n), orderRow(4n)]) }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel all' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog.textContent).toContain('2 open orders in BTC_USDT')
    expect(dialog.textContent).toContain('cannot be undone')
    expect(cancelAllOrders).not.toHaveBeenCalled()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel all' }))
    await waitFor(() => expect(cancelAllOrders).toHaveBeenCalledWith('tok-1', 'BTC_USDT'))
    expect(await screen.findByText('Cancel requests accepted: 2')).toBeTruthy()
    expect(await screen.findByText(/More orders may remain/)).toBeTruthy()
  })

  it('a partial cancel-all is an error toast with the first failure reason in site copy; a full page says "at least N"', async () => {
    cancelAllOrders.mockResolvedValue({ accepted: 499n, skipped: 0n, failed: 1n, more: false, firstErrorCode: 9003, unconfirmed: [] })
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote(Array.from({ length: 500 }, (_, i) => orderRow(BigInt(i + 1)))) }))
    fireEvent.click(screen.getByText('Cancel all', { selector: 'button' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog.textContent).toContain('at least 500 open orders')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel all' }))
    expect(await screen.findByText('1 orders could not be cancelled')).toBeTruthy()
    expect(await screen.findByText('Cancel requests accepted: 499')).toBeTruthy()
    expect(screen.getAllByText(/temporarily unavailable/).length).toBeGreaterThan(0)
  })

  it('separates unknown cancels from known failures and does not recommend another batch write', async () => {
    cancelAllOrders.mockResolvedValue({
      accepted: 1n, skipped: 0n, failed: 2n, more: true, unconfirmed: [9007199254740993n], firstErrorCode: 9001,
    })
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(1n), orderRow(2n), orderRow(3n)]) }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel all' }))
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Cancel all' }))
    expect(await screen.findByText('Cancel requests accepted: 1')).toBeTruthy()
    expect(await screen.findByText('Cancel results pending: 1')).toBeTruthy()
    expect(await screen.findByText('1 orders could not be cancelled')).toBeTruthy()
    expect(screen.queryByText(/More orders may remain/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Check status of order 9007199254740993' }))
    await waitFor(() => expect(lookupOrderById).toHaveBeenCalledWith('tok-1', 9007199254740993n))
    expect(cancelAllOrders).toHaveBeenCalledTimes(1)
  })

  it('a paused platform disables cancelling, and the cancel-all button is off with nothing to cancel', () => {
    platform = 'PAUSED'
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n)]) }))
    expect(screen.getByRole('button', { name: 'Cancel' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByRole('button', { name: 'Cancel all' }).hasAttribute('disabled')).toBe(true)
  })

  it('a full page says it is a page, and a failed refresh keeps the last list with a retry', () => {
    const data = tradeData({ openOrders: remote(Array.from({ length: 500 }, (_, i) => orderRow(BigInt(i + 1)))) })
    renderTrade(<BottomPanel sym={BTC} />, data)
    expect(screen.getByText('Latest 500 only')).toBeTruthy()
    expect(tab(/Open orders/).textContent).toContain('500+')
    cleanup()
    const failing = tradeData({ openOrders: remote([orderRow(3n)], { kind: 'error' }) })
    renderTrade(<BottomPanel sym={BTC} />, failing)
    expect(screen.getByText(/Refresh failed/)).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(failing.openOrders.reload).toHaveBeenCalled()
  })

  it('empty and loading states are drawn by the table, not left blank', () => {
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote<OrderView[]>([]) }))
    expect(screen.getByText('No open orders in BTC_USDT.')).toBeTruthy()
  })
})

describe('positions', () => {
  it('shows the position with the mark-price basis, signed PnL, liquidation price and mode', () => {
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Positions/)
    expect(screen.getByText('Long')).toBeTruthy()
    expect(screen.getByText('65000.00000')).toBeTruthy() // entry
    expect(screen.getByText('+100.00')).toBeTruthy() // 未实现盈亏带正负号
    expect(screen.getByText('58000.00000')).toBeTruthy()
    expect(screen.getByText('Cross 10x')).toBeTruthy()
    expect(screen.getByText('PnL and liquidation price are at mark price')).toBeTruthy()
  })

  it('hides rows without a position and other contracts', () => {
    const data = tradeData({ positions: remote(positionsView((w) => { ((w['positions'] as Record<string, unknown>[])[0] as Record<string, unknown>)['net'] = '0.00000000' })) })
    renderTrade(<BottomPanel sym={BTC} />, data)
    open(/Positions/)
    expect(screen.getByText('No open position in BTC_USDT.')).toBeTruthy()
  })

  it('without the account endpoints the tab says "not enabled in this environment" instead of failing', () => {
    renderTrade(<BottomPanel sym={BTC} />, bareData())
    open(/Positions/)
    expect(screen.getByText('Not enabled in this environment')).toBeTruthy()
  })

  const scenario = (net = '1.00000000', terminal: OrderView['status'] = 'ORDER_STATUS_FILLED', filled = 100000000n) => {
    placeOrder.mockReset().mockImplementation(async (_token, order: { clientOrderId: string }) => ({ exchOrderId: BigInt(placeOrder.mock.calls.length), clientOrderId: order.clientOrderId }))
    lookupOrderById.mockImplementation(async (_token, id: bigint) => {
      const order = placeOrder.mock.calls[id === 1n ? 0 : 1]?.[1] as Partial<OrderView>
      return orderRow(id, { ...order, status: id === 1n ? terminal : 'ORDER_STATUS_FILLED', filledQty: id === 1n ? filled : 100000000n })
    })
    const start = { ...positionsWire(), positions: [{ ...(positionsWire()['positions'] as object[])[0], net }] }
    vi.stubGlobal('fetch', vi.fn()
      .mockImplementationOnce(async () => Response.json(start))
      .mockImplementation(async () => Response.json({ ...start, acct_seq: '13', positions: [] })))
    const wire = riskParamsWire()
    const items = wire['items'] as Record<string, unknown>[]
    items[0]!['market_order'] = { enabled: true, protection_band_bps: 200, min_qty: '0.01000000', max_qty: '2.00000000', qty_step: '0.01000000' }
    return tradeData({ positions: remote(positionsFromWire(start)), riskParams: remote(riskParamsFromWire(wire)) })
  }

  const confirmAction = (name: string) => {
    open(/Positions/)
    fireEvent.click(screen.getByRole('button', { name }))
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name }))
  }

  it('submits an actual protected reduce-only market sell for a long position', async () => {
    renderTrade(<BottomPanel sym={BTC} />, scenario())
    confirmAction('Close position')
    expect(await screen.findByText('Close order accepted')).toBeTruthy()
    expect(placeOrder).toHaveBeenCalledExactlyOnceWith('tok-1', expect.objectContaining({
      symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null, qty: 100000000n, reduceOnly: true,
    }), expect.anything())
  })

  it('reverses a short with two market buys only after a full close and a newer flat view', async () => {
    renderTrade(<BottomPanel sym={BTC} />, scenario('-1.00000000'))
    confirmAction('Reverse position')
    expect(await screen.findByText('Reverse order filled')).toBeTruthy()
    expect(placeOrder.mock.calls.map((args) => args[1])).toEqual([
      expect.objectContaining({ side: 'SIDE_BUY', qty: 100000000n, reduceOnly: true, type: 'ORDER_TYPE_MARKET' }),
      expect.objectContaining({ side: 'SIDE_BUY', qty: 100000000n, reduceOnly: false, type: 'ORDER_TYPE_MARKET' }),
    ])
    expect(placeOrder.mock.calls[0]?.[1].clientOrderId).not.toBe(placeOrder.mock.calls[1]?.[1].clientOrderId)
  })

  it('never opens the reverse leg after a partial IOC close', async () => {
    renderTrade(<BottomPanel sym={BTC} />, scenario('1.00000000', 'ORDER_STATUS_CANCELED', 50000000n))
    confirmAction('Reverse position')
    expect(await screen.findByText('Close order did not fully fill')).toBeTruthy()
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('does not send a close when the confirmed quantity changed', async () => {
    const data = scenario()
    const w = positionsWire()
    const row = (w['positions'] as Record<string, unknown>[])[0]!
    row['net'] = '0.50000000'
    vi.stubGlobal('fetch', vi.fn(async () => Response.json(w)))
    renderTrade(<BottomPanel sym={BTC} />, data)
    confirmAction('Reverse position')
    expect(await screen.findByText('The current position could not be verified. No order was sent.')).toBeTruthy()
    expect(placeOrder).not.toHaveBeenCalled()
  })

  it('never opens the reverse leg after a fully filled close across an incarnation change', async () => {
    const data = scenario()
    vi.stubGlobal('fetch', vi.fn()
      .mockResolvedValueOnce(Response.json(positionsWire()))
      .mockResolvedValueOnce(Response.json({ ...positionsWire(), incarnation: '2', acct_seq: '13', positions: [] })))
    renderTrade(<BottomPanel sym={BTC} />, data)
    confirmAction('Reverse position')
    expect(await screen.findByText(/A flat position could not be confirmed/)).toBeTruthy()
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('allows reduce-only close when the contract is close-only and disables reversal', () => {
    renderTrade(<BottomPanel sym={{ ...BTC, tradingState: 'CLOSE_ONLY' }} />, scenario())
    open(/Positions/)
    expect(screen.getByRole('button', { name: 'Close position' }).hasAttribute('disabled')).toBe(false)
    expect(screen.getByRole('button', { name: 'Reverse position' }).hasAttribute('disabled')).toBe(true)
  })

  it('scopes the filter to the current contract by default and shows other positions when cleared', () => {
    const w = positionsWire()
    const item = (w['positions'] as object[])[0]
    w['positions'] = [item, { ...item, symbol: 'ETH_USDT', net: '-1.000000' }]
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ positions: remote(positionsFromWire(w)) }))
    open(/Positions/)
    const filter = screen.getByRole('checkbox', { name: 'Only show current contract' })
    expect(filter.getAttribute('aria-checked')).toBe('true')
    expect(screen.queryByText('ETH_USDT')).toBeNull()
    fireEvent.click(filter)
    expect(screen.getByText('ETH_USDT')).toBeTruthy()
  })

  it('leaves off the symbol at the server for every unfiltered account list', async () => {
    const fill = { tradeId: 9n, exchOrderId: 4n, symbol: 'ETH_USDT', side: 'SIDE_SELL', price: 1n, qty: 1n, role: 'LIQUIDITY_ROLE_TAKER', tsNs: 0n }
    queryClosedOrdersPage.mockResolvedValue({ rows: [orderRow(4n, { symbol: 'ETH_USDT' })], next: null })
    queryFills.mockResolvedValue([fill])
    const requests = vi.fn(async (input: string) => {
      const url = new URL(input, 'https://exchange.test')
      if (url.pathname.endsWith('/orders')) return Response.json([])
      return Response.json({ coverage: { state: 'complete', from: null, through: null }, next_cursor: '', entries: [] })
    })
    vi.stubGlobal('fetch', requests)
    renderTrade(<BottomPanel sym={BTC} />)
    fireEvent.click(screen.getByRole('checkbox', { name: 'Only show current contract' }))
    await waitFor(() => expect(requests).toHaveBeenCalledWith('/api/v1/orders?status=open&limit=500', expect.anything()))
    expect(screen.queryByRole('button', { name: 'Cancel all' })).toBeNull()

    open(/Order history/i)
    await waitFor(() => expect(queryClosedOrdersPage).toHaveBeenCalledWith('tok-1', undefined, 50, null, expect.anything()))
    expect(await screen.findByText('ETH_USDT')).toBeTruthy()

    open(/Trades/i)
    await waitFor(() => expect(queryFills).toHaveBeenCalledWith('tok-1', { symbol: undefined, limit: 100 }, expect.anything()))
    expect(await screen.findByText('ETH_USDT')).toBeTruthy()

    open(/Position history/i)
    await waitFor(() => {
      const paths = requests.mock.calls.map(([url]) => new URL(url, 'https://exchange.test'))
      expect(paths.some((url) => url.pathname.endsWith('/positions/history') && !url.searchParams.has('symbol'))).toBe(true)
    })
  })

})

describe('isolated margin', () => {
  const isolatedData = (extra: Partial<ReturnType<typeof tradeData>> = {}) => tradeData({
    positions: remote(positionsView((w) => { ((w['positions'] as Record<string, unknown>[])[0] as Record<string, unknown>)['mode'] = 'isolated' })),
    ...extra,
  })
  it('an isolated position has a Margin button that opens the dialog; a cross position has none', () => {
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Positions/)
    expect(screen.queryByRole('button', { name: 'Margin' })).toBeNull()
    cleanup()
    renderTrade(<BottomPanel sym={BTC} />, isolatedData())
    open(/Positions/)
    fireEvent.click(screen.getByRole('button', { name: 'Margin' }))
    expect(screen.getByRole('dialog', { name: 'BTC_USDT isolated margin' })).toBeTruthy()
  })
  it('a paused platform, or a deployment without user commands, disables the Margin button', () => {
    platform = 'PAUSED'
    renderTrade(<BottomPanel sym={BTC} />, isolatedData())
    open(/Positions/)
    expect(screen.getByRole('button', { name: 'Margin' }).hasAttribute('disabled')).toBe(true)
    cleanup()
    platform = 'RUNNING'
    markCapability('user-command', 'unavailable')
    renderTrade(<BottomPanel sym={BTC} />, isolatedData())
    open(/Positions/)
    expect(screen.getByRole('button', { name: 'Margin' }).hasAttribute('disabled')).toBe(true)
    resetCapabilitiesForTest()
  })
  it('after a successful change the positions and the balance are re-read', async () => {
    adjustIsolatedMargin.mockResolvedValue({ duplicate: false, acctSeq: 1n })
    const data = isolatedData()
    renderTrade(<BottomPanel sym={BTC} />, data)
    open(/Positions/)
    fireEvent.click(screen.getByRole('button', { name: 'Margin' }))
    fireEvent.change(screen.getByLabelText('Amount (USDT)'), { target: { value: '1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await waitFor(() => expect(data.positions.reload).toHaveBeenCalled())
    expect(data.balance.reload).toHaveBeenCalled()
  })
})

describe('order quota is re-read after our own cancels', () => {
  it('one cancel and a cancel-all each read it again, success or failure', async () => {
    cancelAllOrders.mockResolvedValue({ accepted: 1n, skipped: 0n, failed: 0n, more: false, firstErrorCode: null, unconfirmed: [] })
    lookupOrderById.mockResolvedValue(orderRow(3n, { status: 'ORDER_STATUS_CANCELED' }))
    const data = tradeData({ openOrders: remote([orderRow(3n), orderRow(4n)]) })
    function Host() {
      const [fresh, setFresh] = useState(false)
      return (
        <TradeDataContext.Provider value={fresh ? { ...data, openOrders: remote([orderRow(4n)]) } : data}>
          <button onClick={() => setFresh(true)}>Apply fresh open orders</button>
          <BottomPanel sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Host />)
    fireEvent.click(screen.getAllByRole('button', { name: 'Cancel' })[0] as HTMLElement)
    await waitFor(() => expect(data.orderQuota.reload).toHaveBeenCalledTimes(1))
    fireEvent.click(await screen.findByRole('button', { name: 'Check status of order 3' }))
    expect(await screen.findByText('Order 3: Cancelled')).toBeTruthy()
    expect(screen.getAllByRole('button', { name: 'Cancel' })).toHaveLength(1)
    expect(tab(/Open orders/).textContent).toContain('1')
    expect(data.orderQuota.reload).toHaveBeenCalledTimes(1)
    expect((screen.getByRole('button', { name: 'Cancel all' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Apply fresh open orders' }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel all' }))
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Cancel all' }))
    await waitFor(() => expect(data.orderQuota.reload).toHaveBeenCalledTimes(2))
  })
})


describe('order history and trades', () => {
  it('history lists finished orders for this contract only and explains a rejection in site copy', async () => {
    queryClosedOrdersPage.mockResolvedValue({ rows: [orderRow(5n, { status: 'ORDER_STATUS_REJECTED', errCode: 4011, errMsg: '市价单遇到空的对手盘', remainingQty: 0n }), orderRow(4n, { status: 'ORDER_STATUS_CANCELED' })], next: null })
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Order history/)
    expect(await screen.findByText(/no orders on the other side of the order book/)).toBeTruthy()
    expect(queryClosedOrdersPage).toHaveBeenCalledWith('tok-1', 'BTC_USDT', 50, null, expect.anything())
    expect(screen.getByText('Rejected')).toBeTruthy()
    expect(screen.getByText('Cancelled')).toBeTruthy()
    expect(document.body.textContent).not.toContain('市价单')
  })

  it('keeps history rows during a live refresh and leaves an older page in place', async () => {
    const first = { rows: [orderRow(101n, { status: 'ORDER_STATUS_CANCELED' })], next: 'older' }
    const updated = { ...first, rows: [orderRow(102n, { status: 'ORDER_STATUS_FILLED' })] }
    let completeRefresh!: (page: typeof updated) => void
    const pending = new Promise<typeof updated>((resolve) => { completeRefresh = resolve })
    queryClosedOrdersPage
      .mockResolvedValueOnce(first)
      .mockReturnValueOnce(pending)
      .mockResolvedValueOnce({ rows: [orderRow(100n, { status: 'ORDER_STATUS_CANCELED' })], next: null })

    function HistoryHost() {
      const [activity, setActivity] = useState(0)
      return (
        <TradeDataContext.Provider value={tradeData({ activity })}>
          <button onClick={() => setActivity((n) => n + 1)}>Receive order event</button>
          <BottomPanel sym={BTC} />
        </TradeDataContext.Provider>
      )
    }

    renderTrade(<HistoryHost />)
    open(/Order history/)
    const original = await screen.findByRole('cell', { name: '101' })
    fireEvent.click(screen.getByRole('button', { name: 'Receive order event' }))
    await waitFor(() => expect(queryClosedOrdersPage).toHaveBeenCalledTimes(2))
    expect(screen.getByRole('cell', { name: '101' })).toBe(original)
    expect(screen.getByRole('button', { name: 'Next page' })).toBeTruthy()
    await act(async () => { completeRefresh(updated) })
    expect(screen.getByRole('cell', { name: '102' })).toBeTruthy()

    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    const older = await screen.findByRole('cell', { name: '100' })
    fireEvent.click(screen.getByRole('button', { name: 'Receive order event' }))
    expect(screen.getByRole('cell', { name: '100' })).toBe(older)
    expect(queryClosedOrdersPage.mock.calls.map((call) => call[3])).toEqual([null, null, 'older'])
  })

  it.each([null, 6010, 9001])('pages past a rejected order with no ID and handles a second-page error %s', async (code) => {
    const cursor = 'opaque+/=cursor'
    const row = {
      exch_order_id: '0', client_order_id: 'order-rejected', symbol: 'BTC_USDT',
      side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
      price: '65000.00000', qty: '1.00000000', filled_qty: '0.00000000', remaining_qty: '0.00000000',
      status: 'ORDER_STATUS_REJECTED', err_code: 3001, err_msg: 'insufficient margin', ts_ns: '1795495796123000000',
    }
    const fetch = vi.fn()
    fetch.mockResolvedValueOnce(Response.json(
      [...Array.from({ length: 49 }, (_, i) => ({ ...row, exch_order_id: String(100 - i), client_order_id: `order-${i}` })), row],
      { headers: { 'X-Next-Cursor': cursor } },
    ))
    if (code !== null) {
      fetch.mockResolvedValueOnce(Response.json(
        { err_code: code, err_msg: 'test error', retry: 'RETRY_BACKOFF', retry_after_ms: '0', request_id: 'test' },
        { status: code === 6010 ? 409 : 503 },
      ))
    }
    fetch.mockResolvedValueOnce(Response.json([]))
    vi.stubGlobal('fetch', fetch)
    queryClosedOrdersPage.mockImplementation(queryClosedOrdersPageReal)
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Order history/)
    fireEvent.click(await screen.findByRole('button', { name: 'Next page' }))
    if (code !== null) fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('No finished orders in BTC_USDT yet.')).toBeTruthy()
    const queries = fetch.mock.calls.map(([path]) => Object.fromEntries(new URL(path as string, 'https://test.invalid').searchParams))
    const first = { status: 'closed', symbol: 'BTC_USDT', limit: '50' }
    const older = { ...first, cursor }
    expect(queries).toEqual(code === null ? [first, older] : [first, older, code === 6010 ? first : older])
    expect((screen.queryByRole('button', { name: 'Next page' }) as HTMLButtonElement | null)?.disabled ?? true).toBe(true)
  })

  it('trades list newest first, with the role in words', async () => {
    const fill = (id: bigint, role: Fill['role']): Fill => ({ tradeId: id, exchOrderId: 3n, symbol: 'BTC_USDT', side: 'SIDE_BUY', price: 6500000000n, qty: 100000000n, role, tsNs: 1791378410146652000n })
    queryFills.mockResolvedValue([fill(1n, 'LIQUIDITY_TAKER'), fill(2n, 'LIQUIDITY_MAKER')])
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Trades/)
    await screen.findByText('Maker')
    const roles = screen.getAllByRole('row').slice(1).map((r) => within(r).queryByText(/Maker|Taker/)?.textContent)
    expect(roles).toEqual(['Maker', 'Taker'])
    expect(queryFills).toHaveBeenCalledWith('tok-1', { symbol: 'BTC_USDT', limit: 100 }, expect.anything())
  })

  it('a failed history read is an error state with a retry, not an empty table', async () => {
    queryClosedOrdersPage.mockRejectedValueOnce(new ApiError(503, { errCode: 9001, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: 0n, requestId: 'r' }, 'x')).mockResolvedValue({ rows: [], next: null })
    renderTrade(<BottomPanel sym={BTC} />)
    open(/Order history/)
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('No finished orders in BTC_USDT yet.')).toBeTruthy()
  })
})

describe('phone width', () => {
  it('draws each row as a card instead of a table row', () => {
    vi.stubGlobal('matchMedia', (q: string) => ({ matches: q.includes('767'), addEventListener: () => undefined, removeEventListener: () => undefined }))
    renderTrade(<BottomPanel sym={BTC} />, tradeData({ openOrders: remote([orderRow(3n)]), positions: remote(positionsView()) }))
    expect(screen.queryByRole('table')).toBeNull()
    const cards = screen.getAllByRole('listitem')
    expect(cards).toHaveLength(1)
    expect(within(cards[0] as HTMLElement).getByRole('button', { name: 'Cancel' })).toBeTruthy()
    expect(within(cards[0] as HTMLElement).getByText('Price')).toBeTruthy()
  })
})

describe('state sanity', () => {
  it('UNAVAILABLE is what a bare backend gives the positions tab', () => {
    expect(bareData().positions.state).toEqual(UNAVAILABLE)
  })
})
