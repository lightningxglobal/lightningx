import { it, expect, vi } from 'vitest'
import { orderView, historyFills, accountBalance } from './views'
vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
it('preserves large order IDs and scales partial BTC quantities', async () => {
  vi.stubGlobal('fetch', async () =>
    Response.json([
      {
        symbol: 'BTC_USDT',
        price_scale: 2,
        qty_scale: 6,
        min_qty: '0.000001',
        tick_size: '0.01',
        step_size: '0.000001',
        trading_state: 'LISTED',
        instrument_id: 1,
      },
    ]),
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
it('reads Rust funding timestamps and settled rates without inventing forecasts', async () => {
  const { getFunding } = await import('../market')
  vi.stubGlobal('fetch', async (path: string) =>
    Response.json(
      path.startsWith('/api/funding-history')
        ? { items: [{ id: '1', rate_e9: '-150000', time_ns: '100' }], first: '100', last: '100', next: null }
        : {
            funding: [{ symbol: 'BTC_USDT', next_settlement_at_ms: 123456, last_rate_e9: -150000, premium_twap_e9: 2 }],
          },
    ),
  )
  expect(await getFunding('BTC_USDT')).toEqual({
    settled: { value: -150000n, scale: 9 },
    predicted: null,
    nextSettlementNs: 123456000000n,
  })
})
it.each([false, true])('distinguishes a boot placeholder from a settled zero (has history=%s)', async (hasHistory) => {
  const { getFunding } = await import('../market')
  vi.stubGlobal('fetch', async (path: string) =>
    Response.json(
      path.startsWith('/api/funding-history')
        ? { items: hasHistory ? [{ id: '1', rate_e9: '0', time_ns: '100' }] : [], first: '100', last: '100', next: null }
        : { funding: [{ symbol: 'BTC_USDT', last_rate_e9: 0, next_settlement_at_ms: 234 }] },
    ),
  )
  expect((await getFunding('BTC_USDT')).settled).toEqual(hasHistory ? { value: 0n, scale: 9 } : null)
})
