import { expect, loginUi, newAccount, test } from './helpers'

test('opens PnL from the account menu and shows position history on a small screen', async ({ page, request, problems }) => {
  const account = await newAccount(request, 'pnl')
  const day = new Date(Date.now() - 86_400_000).toISOString().slice(0, 10)
  const coverage = { state: 'partial', from: `${day}T00:00:00Z`, through: `${day}T12:00:00Z` }
  const unavailable = { state: 'unavailable', from: null, through: null }
  await page.route('**/api/v1/account/pnl?*', (route) => {
    const next = new URL(route.request().url()).searchParams.has('cursor')
    return route.fulfill({ json: {
      asset: 'USDT', as_of: { version: 'snapshot-1', posting_through: coverage.through },
      coverage: { booked: coverage, equity: unavailable, cash_flows: unavailable },
      entries: [
        next
          ? { date: day, symbol: 'BTC_USDT', realized_pnl: '2.00', fees: '1.25', funding_pnl: '-0.50', net_pnl: '0.25' }
          : { date: day, symbol: 'ETH_USDT', realized_pnl: '0.00', fees: '0.00', funding_pnl: '0.00', net_pnl: '0.00' },
      ],
      next_cursor: next ? null : 'page-two',
    } })
  })
  await page.route('**/api/v1/positions/history?*', (route) => route.fulfill({ json: {
    as_of: { version: 'snapshot-1', posting_through: coverage.through },
    coverage,
    entries: [{
      position_id: '22', symbol: 'BTC_USDT', settle_asset: 'USDT', side: 'LONG',
      opened_at: '2026-12-01T10:00:00Z', closed_at: '2026-12-02T11:00:00Z', quantity: '0.010',
      entry_price: '45000.10', exit_price: '45002.10', realized_pnl: '2.00', fees: '1.25',
      funding_pnl: '-0.50', net_pnl: '0.25', close_kind: 'trade', partial: false,
    }],
    next_cursor: null,
  } }))

  await loginUi(page, account.username)
  await page.getByRole('button', { name: 'Account menu' }).click()
  await page.getByRole('menuitem', { name: 'Futures PnL analysis' }).click()
  await expect(page.getByRole('heading', { name: 'Futures PnL analysis' })).toBeVisible()
  await expect(page.getByRole('img', { name: 'Daily observed realized PnL' }).locator('canvas').first()).toBeVisible()
  const pnl = page.getByRole('table', { name: 'Daily breakdown' })
  await expect(pnl.getByRole('cell', { name: day })).toBeVisible()
  await expect(pnl.getByRole('cell', { name: '-0.50', exact: true })).toBeVisible()
  await expect(page.getByRole('img', { name: 'Daily observed net PnL' }).locator('canvas').first()).toBeVisible()
  await expect(page.getByText('Historical equity is unavailable')).toBeVisible()

  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/trade/BTC_USDT')
  await page.locator('.trade-mobile-bar').getByRole('tab', { name: 'Positions', exact: true }).click()
  await page.getByRole('tab', { name: 'Position history' }).click()
  const table = page.getByRole('table', { name: 'Position history' })
  await expect(table.getByRole('cell', { name: '0.010' })).toBeVisible()
  await expect(table.getByRole('cell', { name: '-0.50 USDT', exact: true })).toBeAttached()
  await expect(table.getByRole('cell', { name: '0.25 USDT', exact: true })).toBeAttached()
  const scroll = await table.evaluate((element) => {
    const wrapper = element.parentElement!
    wrapper.scrollLeft = wrapper.scrollWidth
    return wrapper.scrollLeft
  })
  expect(scroll).toBeGreaterThan(0)
  // The all-in-one fixture returns 422 for the separate previous-close request.
  const analyticsProblems = problems.filter((problem) =>
    !/^console\.error: .*status of 422 .*\[http:\/\/127\.0\.0\.1:\d+\/api\/v1\/market\/klines\?symbol=BTC_USDT&interval=1d&end_time=\d+&limit=1\]$/.test(problem),
  )
  expect(analyticsProblems).toEqual([])
})
