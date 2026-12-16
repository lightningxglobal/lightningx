import { it, expect, vi } from 'vitest'
import { findOrder, orderView, historyFills, accountBalance } from './views'
vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
it('preserves large order IDs and scales partial BTC quantities', async () => {
  vi.stubGlobal('fetch', async () =>
    Response.json({ version: 1, instruments: [
      {
        symbol: 'BTC_USDT',
        price_scale: 2,
        qty_scale: 6,
        rules: { limit_min_qty: '0.000001', tick_size: '0.01', limit_qty_step: '0.000001' },
        lifecycle: 'LISTED', trading_mode: 'OPEN',
        instrument_id: 1,
      },
    ] }),
  )
  expect(
    await orderView({
      order_id: '9007199254740993',
      symbol: 'BTC_USDT',
      price: '101.2',
      quantity: '0.001',
      filled_quantity: '0.0005',
      status: 'partially_filled',
      type: 'limit',
      time_in_force: 'post_only',
      side: 'sell',
      created_at: 123,
      client_order_id: null,
    }),
  ).toMatchObject({ exchOrderId: 9007199254740993n, remainingQty: 500n, price: 10120n, status: 'ORDER_STATUS_PARTIALLY_FILLED' })
})
it('keeps the literal client label all and refuses an ambiguous single-order lookup', async () => {
  const row = {
    client_order_id: 'all', symbol: 'BTC_USDT', status: 'open', price: '100',
    quantity: '1', filled_quantity: '0', type: 'limit', side: 'buy', time_in_force: 'gtc', created_at: 123,
  }
  const read = vi.fn(async () => Response.json({
    items: ['8', '7'].map(order_id => ({ ...row, order_id })), total_pages: 1,
  }))
  vi.stubGlobal('fetch', read)
  await expect(findOrder('token', { client_order_id: 'all' })).rejects.toThrow('Multiple orders')
  expect(read).toHaveBeenCalledWith(expect.stringContaining('client_order_id=all'), expect.anything())
})
it('applies fill filters before pagination', async () => {
  const read = vi.fn(async () => Response.json({ items: [], total_pages: 2 }))
  vi.stubGlobal('fetch', read)
  await historyFills('token', { range: '7d', symbol: 'BTC_USDT', side: 'SIDE_BUY' }, '2')
  expect(read).toHaveBeenCalledWith(expect.stringMatching(/page=2.*side=buy.*start_ms=/), expect.anything())
})
it('does not round wallet and equity or include unrealized profit in wallet', async () => {
  vi.stubGlobal('fetch', async (p: string) =>
    Response.json(
      p.includes('funding')
        ? { items: [{ user_id: 2, asset: 'USDT', balance: '4', available: '3', frozen: '1' }] }
        : {
            equity: '10.00000001',
            available: '8',
            unrealized_pnl: '1',
            order_margin: '1',
            used_margin: '0',
            status: 'normal',
            mark_available: true,
          },
    ),
  )
  const a = (await accountBalance('token')).assets[0]!
  expect(a.trading.walletBalance.value).toBe(900000001n)
  expect(a.equity?.value).toBe(1400000001n)
})
it('shows normal OMS risk when a valid mark exists', async () => {
  vi.stubGlobal('fetch', async (p: string) =>
    Response.json(
      p.includes('funding')
        ? { items: [{ user_id: 2, asset: 'USDT', balance: '4', available: '3', frozen: '1' }] }
        : {
            equity: '10',
            available: '8',
            unrealized_pnl: '1',
            order_margin: '1',
            used_margin: '0',
            status: 'normal',
            mark_available: true,
          },
    ),
  )
  expect((await accountBalance('token')).assets[0]?.trading.riskState).toBe('healthy')
})
it.each([null, '0', '-150000'])('loads settled rate %s and prediction from one in-memory quote', async (last_rate_e9) => {
  const { getFunding } = await import('../market')
  const get = vi.fn(async () => Response.json({
    funding: [{ symbol: 'BTC_USDT', next_settlement_at_ms: 123456, last_rate_e9, settled_at_ms: last_rate_e9 ? 100 : 0,
      predicted_rate_e9: '12000', interval_secs: 3600, sample_count: 60 }],
  }))
  vi.stubGlobal('fetch', get)
  expect(await getFunding('BTC_USDT')).toEqual({
    settled: last_rate_e9 === null ? null : { value: BigInt(last_rate_e9), scale: 9 },
    predicted: { value: 12000n, scale: 9 },
    partial: false,
    nextSettlementNs: 123456000000n,
    settledAtNs: last_rate_e9 ? 100000000n : 0n,
  })
  expect(get).toHaveBeenCalledTimes(1)
  expect(get).toHaveBeenCalledWith('/api/pub/v1/funding?symbol=BTC_USDT', expect.anything())
})

it('loads public instrument rules without opening halted, restricted or ambiguous books', async () => {
  const { catalog, defaultLeverages } = await import('./market')
  const instruments = ['ETH_USDT', 'BTC_USDT', 'BTC_USDT_X', 'SOL_USDT', 'XRP_USDT'].map((symbol, index) => ({
    symbol, instrument_id: index + 1, price_scale: 2, qty_scale: 3, lifecycle: 'LISTED',
    trading_mode: ['OPEN', 'OPEN', 'OPEN', 'HALTED', 'CLOSE_ONLY'][index],
    rules: { tick_size: '0.1', limit_min_qty: '0.002', limit_qty_step: '0.001', default_leverage: 5 },
  }))
  const get = vi.fn(async () => Response.json({ version: 12, instruments }))
  vi.stubGlobal('fetch', get)
  const rows = await catalog()
  expect(get).toHaveBeenCalledWith('/api/pub/v1/instruments', expect.anything())
  expect(rows.map((s) => s.tradingState)).toEqual(['TRADING', 'HALTED', 'CLOSE_ONLY'])
  expect(rows[0]).toMatchObject({ symbol: 'ETH_USDT', tickSize: 10n, minQty: 2n })
  expect(defaultLeverages.get('ETH_USDT')).toBe(5)
})
