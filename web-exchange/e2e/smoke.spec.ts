import { connStatus, expect, newAccount, PASSWORD, test } from './helpers'

test('页面能开，而且是我们的页面', async ({ page, problems }) => {
  await page.goto('/login')
  await expect(page).toHaveTitle(/Exchange/)
  await expect(page.getByRole('button', { name: 'Log in' })).toBeVisible()
  expect(problems, 'console 不该有错误').toEqual([])
})

// 路由与登录守卫在真浏览器里走一遍（基座的验收：每个地址都能打开；受保护页跳登录、登录后回到原地址）。
test('未登录：首页是落地页、交易页可看、受保护页跳登录并在登录后回到原地址', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'route')
  await page.goto('/')
  await expect(page).toHaveURL(/\/$/)
  await expect(page.getByTestId('home-page')).toBeVisible()
  await expect(page.getByRole('heading', { level: 1, name: 'Professional perpetual contract trading' })).toBeVisible()
  await page.goto('/trade/ETH_USDT')
  await expect(connStatus(page)).toHaveText('Connected')
  await expect(page.getByTestId('login-required')).toHaveCount(2)
  await page.goto('/history/ledger')
  await expect(page).toHaveURL(/\/login\?next=%2Fhistory%2Fledger$/)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(page).toHaveURL(/\/history\/ledger$/)
  await expect(page.getByRole('heading', { level: 1, name: 'Ledger' })).toBeVisible()
  // 资产与记录包的真页面（有各自的测试标识）；账户页同理
  for (const [path, id] of [['/assets', 'assets-page'], ['/history/orders', 'history-page'], ['/history/fills', 'history-page']] as const) {
    await page.goto(path)
    await expect(page.getByTestId(id)).toBeVisible()
  }
  for (const [path, id] of [['/account/security', 'security-page'], ['/account/api-keys', 'apikeys-page']] as const) {
    await page.goto(path)
    await expect(page.getByTestId(id)).toBeVisible()
  }
  // 单进程拓扑没有 API Key 读口（api-keys 能力没开）：页面是「本环境未开启」，不是报错（7.4）
  await page.goto('/account/api-keys')
  await expect(page.getByTestId('apikeys-page')).toBeVisible()
  await expect(page.getByTestId('state-unavailable')).toBeVisible()
  await expect(page.getByRole('alert')).toHaveCount(0)
  // 单进程拓扑里 GET api-keys、balance、ledger 得 404/1017（能力没开，页面按 7.4 降级，README-features 第 11 节）：只放过这三个路径的 404（账本带查询串）
  expect(problems.filter((p) => !(p.includes('status of 404') && /\/api\/v1\/(api-keys|balance|ledger)(\?[^\]]*)?\]$/.test(p))), 'console 不该有错误').toEqual([])
})

// 6.5：视口 1440×800 时交易页不需要滚动整个页面，盘口买卖各放得下 10 档。
test('交易页在 1440×800 下整页不滚动', async ({ page, problems }) => {
  await page.setViewportSize({ width: 1440, height: 800 })
  await page.goto('/trade/BTC_USDT')
  await expect(connStatus(page)).toHaveText('Connected')
  const m = await page.evaluate(() => {
    const h = (sel: string) => (document.querySelector(sel) as HTMLElement).clientHeight
    // 盘口两侧可用的高度 = 盘口面板 − 表头 − 中间那一行（空盘口时还有一行「空」的提示占位，所以不直接量两侧）
    return { scroll: document.documentElement.scrollHeight, inner: window.innerHeight, main: (document.querySelector('.app-main') as HTMLElement).scrollHeight, mainBox: h('.app-main'), sides: h('section.book') - h('.book-cols') - h('.book-mid'), bottom: h('.trade-bottom') }
  })
  expect(m.scroll, '整页不滚动').toBeLessThanOrEqual(m.inner)
  expect(m.main, '外壳内部也不滚动').toBeLessThanOrEqual(m.mainBox)
  expect(m.sides, '买卖各放得下 10 档（每档 20 像素）').toBeGreaterThanOrEqual(2 * 10 * 20)
  expect(m.bottom, '底部页签放得下页签条、表头与至少 3 行').toBeGreaterThanOrEqual(32 + 24 + 3 * 24)
  expect(problems, 'console 不该有错误').toEqual([])
})
