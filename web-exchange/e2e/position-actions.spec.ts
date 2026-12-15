import { expect, loginUi, newAccount, test } from './helpers'

test('reverse confirms a market close, waits for a flat position, then opens the opposite side', async ({ page, request }) => {
  const account = await newAccount(request, 'reverse')
  const head = {
    account: '2147483649', incarnation: '1', acct_seq: '12', event_time_ns: '1793500000000000000',
    status: [], liquidating: false, stale: false, causes: [],
  }
  const btc = {
    symbol: 'BTC_USDT', instrument_id: 1, settle_asset: 'USDT', mode: 'cross', leverage: 10, net: '0.10000000',
    cost: '6500.000000', realized: '0.000000', isolated_margin: '0.000000', mark: '65000.00000',
    mark_upl: '0.000000', funding: '0.000000', maintenance: '32.500000', initial: '65.000000', equity: '0.000000',
    risk_state: 'healthy',
  }
  const eth = { ...btc, symbol: 'ETH_USDT', instrument_id: 2, net: '-1.000000', mark: '3250.0000' }
  let closeFilled = false
  let flatRead = false
  const orders: { client_order_id: string; symbol: string; side: string; type: string; tif: string; qty: string; reduce_only?: boolean; price?: string }[] = []
  await page.route('**/api/v1/positions', async (route) => {
    if (closeFilled) flatRead = true
    await route.fulfill({ json: closeFilled
      ? { ...head, acct_seq: '14', positions: [eth] }
      : { ...head, positions: [btc, eth] } })
  })
  await page.route('**/api/v1/risk-params?*', (route) => route.fulfill({ json: {
    release_id: '5', params_hash_prefix: '9f3a1c2b7d44e0a8', account_limits: { max_open_orders: 200 }, hard_max_open_orders_per_side: 65535,
    items: [{ symbol: 'BTC_USDT', limit_band_bps: 500, asset: 'USDT', asset_scale: 6, max_order_notional: '1000000.000000',
      max_open_orders: 50, default_leverage: 10, max_leverage: 200, brackets: [{ notional_up_to: '50000.000000', max_leverage: 200 }],
      market_order: { enabled: true, protection_band_bps: 200, min_qty: '0.01000000', max_qty: '2.00000000', qty_step: '0.01000000' } }],
  } }))
  await page.route('**/api/v1/orders', async (route) => {
    if (route.request().method() !== 'POST') return route.fallback()
    if (orders.length === 1) expect(flatRead).toBe(true)
    const order = route.request().postDataJSON() as (typeof orders)[number]
    orders.push(order)
    await route.fulfill({ status: 202, json: { exch_order_id: String(orders.length), client_order_id: order.client_order_id } })
  })
  await page.route('**/api/v1/order?order_id=*', async (route) => {
    const id = new URL(route.request().url()).searchParams.get('order_id')!
    const order = id === '1' ? orders[0]! : orders[1]!
    if (id === '1') closeFilled = true
    await route.fulfill({ json: { ...order, exch_order_id: id, price: '0.00000', filled_qty: order.qty, remaining_qty: '0.00000000',
      status: 'ORDER_STATUS_FILLED', err_code: 0, err_msg: '', ts_ns: head.event_time_ns } })
  })
  await loginUi(page, account.username)

  const bottom = page.getByTestId('bottom-panel')
  await bottom.getByRole('tab', { name: /^Positions/ }).click()
  const filter = bottom.getByRole('checkbox', { name: 'Only show current contract' })
  await expect(filter).toBeChecked()
  await expect(bottom.getByText('ETH_USDT', { exact: true })).toHaveCount(0)
  await filter.uncheck()
  await expect(bottom.getByText('ETH_USDT', { exact: true })).toBeVisible()
  await filter.check()
  await expect(bottom.getByText('ETH_USDT', { exact: true })).toHaveCount(0)

  await bottom.getByRole('button', { name: 'Reverse position' }).click()
  await expect.poll(() => orders.length).toBe(0)
  await page.getByRole('alertdialog').getByRole('button', { name: 'Reverse position' }).click()
  await expect(page.getByText('Reverse order filled')).toBeVisible()
  expect(orders).toHaveLength(2)
  expect(orders).toMatchObject([
    { symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', qty: '0.10000000', reduce_only: true },
    { symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', qty: '0.10000000' },
  ])
  for (const order of orders) expect(order).not.toHaveProperty('price')
  expect(orders[1]).not.toHaveProperty('reduce_only')
  expect(orders[0]!.client_order_id).not.toBe(orders[1]!.client_order_id)
})
