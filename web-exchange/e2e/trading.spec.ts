import { formatFixed, parseWireDecimal } from '../src/shared/format/fixed'
import { chooseSide, connStatus, expect, loginUi, logoutUi, newAccount, orderForm, submitOrder, test } from './helpers'

const book = (page: import('@playwright/test').Page) => page.locator('section.book')

test('刷新页面：用刷新 cookie 换回令牌，连接自己重建', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'alice')
  await loginUi(page, a.username)
  await page.reload()
  await expect(page.getByRole('button', { name: 'Log in' })).toHaveCount(0)
  await expect(connStatus(page)).toHaveText('Connected')
  await expect(page.getByText(a.username)).toBeVisible()
  expect(problems).toEqual([])
})

// 整套里最有价值的一条：浏览器全程没有收到任何用户操作，
// 所以「成交数变 1、委托转全部成交、盘口翻面、最新价」只能来自 WS 推送——
// 同时验了连接、订阅、扇出、解码、渲染。
test('外部穿价成交后，浏览器自己更新（来自 WS 推送）', async ({ page, request, problems }) => {
  const alice = await newAccount(request, 'alice')
  await loginUi(page, alice.username)

  // 1. 浏览器里挂卖单：0.2 @ 65124.50000
  await chooseSide(page, 'Sell')
  const f = orderForm(page)
  await f.price.fill('65124.50000')
  await f.qty.fill('0.20000000')
  await submitOrder(page, 'Sell BTC')
  await expect(page.getByRole('tab', { name: /^Open orders 1$/ })).toBeVisible()
  await expect(book(page).locator('.book-row.ask', { hasText: '65124.50000' })).toHaveCount(1)

  // 服务端旁证：整数、按 scale 放大
  const depth = (await (await request.get('/api/v1/market/depth?symbol=BTC_USDT')).json()) as {
    data: { book_delta: { asks: { price: string; qty: string }[] } }
  }
  expect(depth.data.book_delta.asks).toContainEqual({ price: '65124.50000', qty: '0.20000000' })

  // 2. 另一个账户从外部用 HTTP 穿价买 1.2 @ 65125.50000。页面不共享这个会话，也没有任何用户操作。
  const bob = await newAccount(request, 'bob')
  const placed = await request.post('/api/v1/orders', {
    headers: { Authorization: `Bearer ${bob.token}` },
    data: {
      client_order_id: `x_${bob.username}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC', price: '65125.50000', qty: '1.20000000',
    },
  })
  expect(placed.status()).toBe(202)
  const ack = await placed.json() as { exch_order_id: string; client_order_id: string }
  // acct_seq / acct_incarnation（PlaceOrderResponse 的读后一致令牌）只有带账户流的网关给（gatewayd 给，matchd 不给），
  // 所以只允许这两个可选字段，别的多出来的字段仍算错。
  const { acct_seq: acctSeq, acct_incarnation: acctIncarnation, ...ids } = ack as typeof ack & { acct_seq?: string; acct_incarnation?: string }
  expect(ids).toEqual({ exch_order_id: expect.stringMatching(/^\d+$/), client_order_id: `x_${bob.username}` })
  for (const v of [acctSeq, acctIncarnation]) if (v !== undefined) expect(v).toMatch(/^\d+$/)
  await expect.poll(async () => {
    const orders = await (await request.get('/api/v1/orders', { headers: { Authorization: `Bearer ${bob.token}` } })).json() as { exch_order_id: string; status: string }[]
    return orders.find(o => o.exch_order_id === ack.exch_order_id)?.status
  }).toBe('ORDER_STATUS_PARTIALLY_FILLED')

  // 3. 以下断言之间没有任何用户操作
  // 成交提示来自 fills 推送；已全部成交的单离开「当前委托」，在「历史委托」里
  // 读屏用的提示区里还有一份同样的文字，所以按标题的类名找
  await expect(page.locator('.ui-toast-title', { hasText: 'Order filled' })).toBeVisible()
  await expect(page.getByRole('tab', { name: /^Open orders 0$/ })).toBeVisible()
  // 成交通知覆盖右下角的分页按钮，先按正常操作关闭通知。
  const notifications = page.getByRole('button', { name: 'Dismiss notification' })
  for (let remaining = await notifications.count(); remaining > 0; remaining--) await notifications.first().click()
  const closedOrders = (url: URL) => url.pathname === '/api/v1/orders' && url.searchParams.get('status') === 'closed'
  // 用真实网关返回的游标。只缩小服务端页长，让一个真实成交就能填满一页。
  await page.route(closedOrders, (route) => {
    const url = new URL(route.request().url())
    url.searchParams.set('limit', '1')
    return route.continue({ url: url.href })
  })
  const firstHistory = page.waitForResponse((r) => closedOrders(new URL(r.url())))
  await page.getByRole('tab', { name: 'Order history' }).click()
  // 只数表体的行：表头也有一列叫「Filled」（已成交量）
  await expect(page.locator('tbody').getByRole('row', { name: /Filled/ })).toHaveCount(1)
  const cursor = await (await firstHistory).headerValue('X-Next-Cursor')
  expect(cursor).toBeTruthy()
  const olderHistory = page.waitForRequest((r) => closedOrders(new URL(r.url())))
  const next = page.getByRole('button', { name: 'Next page' })
  await next.click()
  expect(new URL((await olderHistory).url()).searchParams.get('cursor')).toBe(cursor)
  await expect(page.getByText('No finished orders in BTC_USDT yet.')).toBeVisible()
  await expect(next).toBeDisabled()
  // 盘口翻面：卖侧那一档没了，买侧出现 bob 剩下的 1.0 @ 65125.50000
  await expect(book(page).locator('.book-row.ask', { hasText: '65124.50000' })).toHaveCount(0)
  await expect(book(page).locator('.book-row.bid', { hasText: '65125.50000' })).toHaveCount(1)
  // 最新价取 maker 挂单价，不是 taker 的 65125.5。
  // 前提：这是本次 matchd 实例里的第一笔成交（每次 e2e 都起全新实例；别的用例不成交）。
  // 以后加会成交的用例，要么排在它之后，要么换价位，否则这条会莫名其妙变红。
  await expect(page.locator('.ticker strong')).toHaveText('65124.50000')
  await expect(page.getByText('This contract has no trades yet, so there are no candles.')).toHaveCount(0)

  await page.getByRole('tab', { name: /^Trades/ }).click()
  const fill = page.getByRole('row', { name: /Maker/ })
  await expect(fill).toHaveCount(1)
  await expect(fill).toContainText('65124.50000')
  await expect(fill).toContainText('0.20000000')
  expect(problems, 'console 不该有错误').toEqual([])
})

test('tick 不对：前端本地挡住，给出准确文案，且没有发请求、委托数不变', async ({ page, request, problems }) => {
  const a = await newAccount(request)
  await loginUi(page, a.username)
  const posts: string[] = []
  page.on('request', (r) => {
    if (r.method() === 'POST' && r.url().endsWith('/api/v1/orders')) posts.push(r.url())
  })
  const f = orderForm(page)
  await chooseSide(page, 'Sell')
  await f.price.fill('65124.50001')
  await f.qty.fill('0.20000000')
  await f.submit('Sell BTC').click()
  // 真正的错误文案；不能只匹配「最小变动价位 …」——那句静态提示一直在页面上
  await expect(page.getByText('Price must be a multiple of 0.01000')).toBeVisible()
  await expect(page.getByRole('tab', { name: /^Open orders 0$/ })).toBeVisible()
  expect(posts).toEqual([])
  expect(problems).toEqual([])
})

test('挂一张不会成交的单，在界面上撤掉；然后退出', async ({ page, request, problems }) => {
  const a = await newAccount(request)
  await loginUi(page, a.username)
  const f = orderForm(page)
  await chooseSide(page, 'Sell')
  await f.price.fill('65900.00000')
  await f.qty.fill('0.30000000')
  await submitOrder(page, 'Sell BTC')

  await expect(book(page).locator('.book-row.ask', { hasText: '65900.00000' })).toHaveCount(1)
  const row = page.getByRole('row', { name: /65900\.00000/ })
  await expect(row).toContainText('Open')

  await row.getByRole('button', { name: 'Cancel' }).click()
  await expect(page.locator('.ui-toast-title', { hasText: 'Cancel request accepted' })).toBeVisible()
  // 已撤销的单离开「当前委托」，在「历史委托」里显示为已撤销、没有撤单按钮
  await expect(row).toHaveCount(0)
  const check = page.getByRole('button', { name: /^Check status of order \d+$/ })
  const orderId = (await check.textContent())?.match(/\d+$/)?.[0]
  expect(orderId).toBeTruthy()
  const statusResponse = page.waitForResponse((response) => {
    const url = new URL(response.url())
    return response.request().method() === 'GET' && url.pathname === '/api/v1/order' && url.searchParams.get('order_id') === orderId
  })
  await check.click()
  expect((await statusResponse).status()).toBe(200)
  await expect(page.getByRole('status').filter({ hasText: `Order ${orderId}: Cancelled` })).toBeVisible()
  await page.getByRole('tab', { name: 'Order history' }).click()
  await expect(row).toContainText('Cancelled')
  await expect(row.getByRole('button', { name: 'Cancel' })).toHaveCount(0)
  await expect(book(page).locator('.book-row.ask', { hasText: '65900.00000' })).toHaveCount(0)

  await logoutUi(page)
  await expect(page.getByRole('button', { name: 'Log in' })).toBeVisible()
  expect(await page.evaluate(() => sessionStorage.getItem('matching.user'))).toBeNull()
  expect(problems).toEqual([])
})

test('ETH TOB updates after an external order; post-only rejection reaches the visible row', async ({ page, request, problems }) => {
  const a = await newAccount(request)
  const headers = { Authorization: `Bearer ${a.token}` }
  const snapshot = await request.get('/api/v1/market/depth?symbol=ETH_USDT')
  expect(snapshot.status()).toBe(200)
  const initial = await snapshot.json() as { data: { book_delta: { bids: { price: string }[]; asks: { price: string }[] } } }
  // Earlier tests use BTC only. The book may hold a market maker's quotes (the split topology lists ETH with a
  // maker at 3000/3600; matchd's book is empty): the best quotes are read, not assumed. This ask (3299) must be
  // the best ask, and no level may sit at its price.
  const best = (levels: { price: string }[], pick: (a: bigint, b: bigint) => bigint) =>
    levels.length === 0 ? null : levels.map((l) => parseWireDecimal(l.price)).reduce(pick)
  const bestBid = best(initial.data.book_delta.bids, (x, y) => (x > y ? x : y))
  const bestAsk = best(initial.data.book_delta.asks, (x, y) => (x < y ? x : y))
  const ask = 32990000n
  expect(bestBid === null || bestBid < ask, 'no bid crosses 3299').toBe(true)
  expect(bestAsk === null || bestAsk > ask, '3299 is the best ask').toBe(true)
  const show = (v: bigint | null) => (v === null ? '—' : formatFixed(v, 4))
  const tob = (askShown: bigint | null) => `Bid ${show(bestBid)} · Ask ${show(askShown)}`
  await loginUi(page, a.username)
  await page.getByRole('button', { name: 'ETH/USDT' }).click()
  await expect(page.getByLabel('Best bid and ask')).toHaveText(tob(bestAsk))
  const post = (clientOrderId: string, side: string, tif: string) => request.post('/api/v1/orders', {
    headers, data: { client_order_id: clientOrderId, symbol: 'ETH_USDT', side, type: 'ORDER_TYPE_LIMIT', tif, price: formatFixed(ask, 4), qty: '0.100000' },
  })
  const sell = await post(`sell_${a.username}`, 'SIDE_SELL', 'TIME_IN_FORCE_GTC')
  expect(sell.status()).toBe(202)
  const sellAck = await sell.json() as { exch_order_id: string; client_order_id: string }
  await expect(page.getByLabel('Best bid and ask')).toHaveText(tob(ask))
  const cross = await post(`post_${a.username}`, 'SIDE_BUY', 'TIME_IN_FORCE_POST_ONLY')
  expect(cross.status()).toBe(202)
  const crossAck = await cross.json() as { exch_order_id: string; client_order_id: string }
  expect(crossAck.client_order_id).toBe(`post_${a.username}`)
  // 被拒的单不是未了结委托，在「历史委托」里（原因列是本站文案，不再显示错误码，所以下面看状态与文案）
  await page.getByRole('tab', { name: 'Order history' }).click()
  const rejected = page.getByRole('row').filter({ has: page.getByRole('cell', { name: crossAck.exch_order_id, exact: true }) })
  await expect(rejected).toContainText('Rejected')
  await expect(rejected).toContainText('post-only')
  await expect(page.getByLabel('Best bid and ask')).toHaveText(tob(ask))
  const cancel = await request.delete(`/api/v1/order?order_id=${sellAck.exch_order_id}`, { headers })
  expect(cancel.status()).toBe(202)
  await expect(page.getByLabel('Best bid and ask')).toHaveText(tob(bestAsk))
  expect(problems).toEqual([])
})

test('查单恢复已提交但未收到回执的原委托', async ({ page, request }) => {
  const account = await newAccount(request)
  await loginUi(page, account.username)
  let posts = 0
  let originalID = ''
  await page.route('**/api/v1/orders', async (route) => {
    posts++
    const submitted = route.request().postDataJSON() as { client_order_id: string }
    originalID = submitted.client_order_id
    const accepted = await route.fetch()
    expect(accepted.status()).toBe(202)
    await route.fulfill({
      status: 409,
      json: { err_code: 6013, err_msg: '回执未确认', retry: 'RETRY_AFTER_OWN_ACTION', retry_after_ms: '0', request_id: 'e2e-lost-ack' },
    })
  })
  await chooseSide(page, 'Sell')
  const form = orderForm(page)
  await form.price.fill('68000.00000')
  await form.qty.fill('0.10000000')
  await submitOrder(page, 'Sell BTC')
  await expect(page.getByText('Order result pending confirmation')).toBeVisible()
  await expect(page.getByRole('tab', { name: /^Open orders 1$/ })).toBeVisible()
  const response = page.waitForResponse((r) => {
    const url = new URL(r.url())
    return r.request().method() === 'GET' && url.pathname === '/api/v1/order' && url.searchParams.get('client_order_id') === originalID
  })
  await page.getByRole('button', { name: 'Check order status' }).click()
  expect((await response).status()).toBe(200)
  await expect(page.getByText('Order status: Open')).toBeVisible()
  await expect(form.qty).toHaveValue('')
  expect(posts).toBe(1)
})

test('从左侧资金费率数字打开当前合约的历史', async ({ page }) => {
  // 单进程 matchd 没有资金费频道，避免其不可用帧覆盖本用例注入的快照。
  await page.routeWebSocket('**/api/v1/market/ws', () => {})
  await page.route('**/api/v1/market/funding?*', (route) => route.fulfill({
    json: { available: true, settled_rate: '0.00010000', predicted_available: true, predicted_rate: '0.00012000', next_settlement_ns: '0' },
  }))
  await page.route('**/api/v1/market/funding/history?*', async (route) => {
    expect(new URL(route.request().url()).searchParams.get('symbol')).toBe('BTC_USDT')
    await route.fulfill({ json: { data: [], next_cursor: '', retained_from_ns: '0', logged_through_ns: '0' } })
  })
  await page.goto('/trade/BTC_USDT')
  const ticker = page.getByTestId('ticker-bar')
  const rate = ticker.getByRole('button', { name: /funding rate history.*0\.0100%/i })
  await expect(rate).toHaveText('0.0100%')
  await expect(ticker.getByRole('button', { name: /0\.0120%/ })).toHaveCount(0)
  await rate.focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('dialog', { name: 'BTC/USDT funding rate history' })).toBeVisible()
  const emptyHistory = page.getByText('No settled rounds yet')
  await expect(emptyHistory).toBeVisible()

  await page.setViewportSize({ width: 390, height: 844 })
  const trigger = page.getByRole('button', { name: 'How to read funding rate history' })
  await trigger.click()
  const help = page.getByRole('dialog', { name: 'How to read funding rate history' })
  await expect(help).toBeInViewport({ ratio: 1 })
  await expect(help.getByText('Coverage', { exact: true })).toBeInViewport()
  await expect(help.getByText('Book fallback', { exact: true })).toBeInViewport()
  await page.keyboard.press('Escape')
  await expect(help).toHaveCount(0)
  await expect(trigger).toBeFocused()
  await expect(emptyHistory).toBeVisible()
})

test('手机交易页展示行情窗口的成交量加权均价', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  // 隔离单进程环境的不可用行情推送，只验证公开快照到交易页的显示。
  await page.routeWebSocket('**/api/v1/market/ws', () => {})
  await page.route('**/api/v1/market/ticker?*', (route) => route.fulfill({
    json: { available: true, open: '100.00000', high: '101.00000', low: '99.00000', last: '101.00000',
      change: '1.00000', change_pct: '1.000000', volume: '3.00000000', quote_volume: '300.010000' },
  }))
  await page.goto('/trade/BTC_USDT')
  const ticker = page.getByTestId('ticker-bar')
  await expect(ticker.getByText('24h VWAP (USDT)', { exact: true })).toBeAttached()
  const average = ticker.getByText('≈100.00333', { exact: true })
  await average.scrollIntoViewIfNeeded()
  await expect(average).toBeInViewport()
  await average.focus()
  await expect(page.getByRole('tooltip')).toContainText('can be shorter than 24 hours')
})
