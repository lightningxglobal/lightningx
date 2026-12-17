import { expect, test, type Page } from '@playwright/test'

// ?scenario=<name> 只在 mock 构建里读一次；market-* 场景只影响公共行情，不影响 state。
async function signIn(page: Page) {
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('app-shell')).toBeVisible()
}
async function login(page: Page, scenario?: string, path = '/') {
  await page.goto(scenario ? `${path}${path.includes('?') ? '&' : '?'}scenario=${scenario}` : path)
  await signIn(page)
}
const rowSymbols = (page: Page) => page.locator('[data-testid="market-table"] tbody tr .sym').allInnerTexts()

test('总览：成交额卡按计价币分栏、标约 24h；点击进入市场统计，逐行列出全部交易对', async ({ page }) => {
  await login(page)
  const card = page.getByTestId('kpi-volume')
  await expect(card).toContainText('24 小时成交额')
  await expect(card).toContainText('约 24h')
  await expect(page.getByTestId('volume-USDT')).toBeVisible()
  await expect(page.getByTestId('volume-USDC')).toBeVisible()
  await expect(page.getByTestId('volume-BTC')).toBeVisible()
  await expect(page.getByTestId('volume-missing')).toHaveText('3 个品种暂无数据')
  await card.click()
  await expect(page).toHaveURL(/\/market$/)
  await expect(page.getByTestId('market-page')).toBeVisible()
  expect(await rowSymbols(page)).toHaveLength(14)
  await expect(page.getByTestId('sum-active')).toContainText('11 / 14')
  await expect(page.getByTestId('market-table')).toContainText('暂无数据')
})

test('总览：键盘聚焦成交额卡后按 Enter 进入市场统计', async ({ page }) => {
  await login(page)
  await page.getByTestId('kpi-volume').focus()
  await expect(page.getByTestId('kpi-volume')).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/\/market$/)
})

test('市场统计：排序（数值列字符串比较、暂无数据在最后）与搜索，状态同步到 URL', async ({ page }) => {
  await login(page, undefined, '/market')
  await page.getByTestId('sort-quote_volume').click()
  await expect(page).toHaveURL(/sort=quote_volume/)
  await expect(page).toHaveURL(/dir=desc/)
  const desc = await rowSymbols(page)
  expect(desc.slice(0, 3)).toEqual(['BTC_USDT', 'PEPE_USDT', 'ETH_USDT'])
  expect(desc.slice(-3).sort()).toEqual(['BNB_USDT', 'LINK_USDT', 'SOL_USDC'])
  await expect(page.locator('th[aria-sort="descending"]')).toHaveCount(1)
  await page.getByTestId('market-search').locator('input').fill('btc')
  await expect(page).toHaveURL(/q=btc/)
  expect((await rowSymbols(page)).sort()).toEqual(['BTC_USDC', 'BTC_USDT', 'ETH_BTC', 'SOL_BTC'])
  await page.reload() // 会话只在内存里，刷新要重新登录；登录后回到原地址，表格状态保持
  await signIn(page)
  await expect(page.getByTestId('market-search').locator('input')).toHaveValue('btc')
  expect((await rowSymbols(page)).length).toBe(4)
  await expect(page.locator('th[aria-sort="descending"]')).toHaveCount(1)
})

test('市场统计：分页（55 个合约）翻页、改页大小、跳页、深链接', async ({ page }) => {
  await login(page, 'market-many', '/market')
  await expect(page.getByTestId('pager-total')).toHaveText('共 55 个交易对，第 1–20 条')
  expect(await rowSymbols(page)).toHaveLength(20)
  await page.getByTestId('pager-next').click()
  await expect(page).toHaveURL(/page=2/)
  await expect(page.getByTestId('pager-page')).toHaveText('第 2 / 3 页')
  expect((await rowSymbols(page))[0]).toBe('T021_USDT')
  await page.getByTestId('pager-jump').locator('input').fill('3')
  await page.getByTestId('pager-jump-go').click()
  await expect(page.getByTestId('pager-total')).toHaveText('共 55 个交易对，第 41–55 条')
  await page.getByTestId('pager-size').locator('select').selectOption('50')
  await expect(page.getByTestId('pager-page')).toHaveText('第 1 / 2 页')
  expect(await rowSymbols(page)).toHaveLength(50)
  await page.goto('/market?scenario=market-many&q=T0&sort=last&dir=desc&page=2&size=20')
  await signIn(page)
  await expect(page.getByTestId('pager-page')).toHaveText('第 2 / 3 页')
  await expect(page.getByTestId('market-search').locator('input')).toHaveValue('T0')
})

test('市场统计：表头吸顶（表体滚动时表头仍在视口）', async ({ page }) => {
  await login(page, 'market-many', '/market?size=100')
  expect(await rowSymbols(page)).toHaveLength(55)
  const scroll = page.locator('[data-testid="market-table"]').locator('xpath=ancestor::div[contains(@class,"scroll")][1]')
  await scroll.evaluate((e) => e.scrollBy(0, 600))
  const th = page.locator('[data-testid="market-table"] th').first()
  const sb = await scroll.boundingBox()
  const tb = await th.boundingBox()
  expect(tb && sb && Math.abs(tb.y - sb.y) < 2).toBe(true)
})

test('?scenario=market-9001：行情统计未部署（页面与总览卡），没有数字', async ({ page }) => {
  await login(page, 'market-9001')
  await expect(page.getByTestId('volume-state')).toHaveText('行情统计未部署')
  await expect(page.getByTestId('volume-cols')).toHaveCount(0)
  await page.getByTestId('kpi-volume').click()
  await expect(page.getByTestId('market-error')).toContainText('行情统计未部署')
  await expect(page.getByTestId('refresh-error')).toContainText('行情统计未部署（9001）')
  await expect(page.getByTestId('market-table')).toHaveCount(0)
})

test('?scenario=market-error：取不到行情统计，带原因；不影响 state 的数据', async ({ page }) => {
  await login(page, 'market-error')
  await expect(page.getByTestId('volume-state')).toHaveText('取不到行情统计')
  await expect(page.getByTestId('group-card-1')).toContainText('就绪') // state 数据源不受拖累
  await page.getByTestId('kpi-volume').click()
  await expect(page.getByTestId('market-error')).toContainText('取不到行情统计')
  await expect(page.getByTestId('market-error')).toContainText('后台不可达')
})

test('?scenario=market-3014 与 market-empty：具名提示', async ({ page }) => {
  await login(page, 'market-3014', '/market')
  await expect(page.getByTestId('market-error')).toContainText('行情接口限流')
  await login(page, 'market-empty', '/market')
  await expect(page.getByTestId('market-empty')).toContainText('没有交易对')
})

test('窄屏 390：市场页转卡片列表，无横向滚动，翻页控件可用；总览成交额卡不溢出', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await login(page, 'market-many')
  const ov = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)
  expect(ov).toBe(false)
  await page.getByTestId('kpi-volume').click()
  await expect(page.getByTestId('market-table')).toBeVisible()
  await expect(page.locator('[data-testid="market-table"] thead')).not.toBeInViewport()
  const display = await page.locator('[data-testid="market-table"] tbody tr').first().evaluate((e) => getComputedStyle(e).display)
  expect(display).toBe('block')
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)
  expect(overflow).toBe(false)
  await page.getByTestId('pager-next').click()
  await expect(page.getByTestId('pager-page')).toHaveText('第 2 / 3 页')
})

test('state 失败（scenario=down）：总览错误卡与成交额卡并存，成交额照常显示', async ({ page }) => {
  await login(page, 'down')
  await expect(page.getByTestId('overview-error')).toBeVisible()
  await expect(page.getByTestId('volume-USDT')).toBeVisible()
  await expect(page.getByTestId('kpi-volume')).toHaveAttribute('data-view', 'ok')
})

test('state 旧数据灰显（scenario=flaky）：成交额卡不灰显、不隐藏；灰显区里的控件不可聚焦', async ({ page }) => {
  await login(page, 'flaky')
  await expect(page.getByTestId('volume-USDT')).toBeVisible()
  await page.getByTestId('refresh-now').click()
  await expect(page.getByTestId('overview-content')).toHaveAttribute('data-stale', 'true')
  await expect(page.getByTestId('overview-inner')).toHaveAttribute('inert', /.*/)
  await expect(page.getByTestId('kpi-volume')).toHaveAttribute('data-stale', 'false')
  await expect(page.getByTestId('volume-cols')).not.toHaveAttribute('aria-hidden', 'true')
  await expect(page.getByTestId('volume-USDT')).toBeVisible()
})

test('ticker 失败（market-error）：风控组卡仍显示就绪', async ({ page }) => {
  await login(page, 'market-error')
  await expect(page.getByTestId('volume-state')).toHaveText('取不到行情统计')
  await expect(page.getByTestId('group-card-1')).toContainText('就绪')
  await expect(page.getByTestId('overview-content')).toHaveAttribute('data-stale', 'false')
})

test('市场页旧数据灰显（market-flaky）：灰显区 inert，搜索框与翻页按钮不可聚焦', async ({ page }) => {
  await login(page, 'market-flaky', '/market')
  await expect(page.getByTestId('market-table')).toBeVisible()
  await page.getByTestId('refresh-now').click()
  await expect(page.getByTestId('market-content')).toHaveAttribute('data-stale', 'true')
  await expect(page.getByTestId('market-inner')).toHaveAttribute('inert', /.*/)
  await page.getByTestId('refresh-now').focus()
  await page.keyboard.press('Tab')
  const inInert = await page.evaluate(() => !!document.activeElement?.closest('[inert]'))
  expect(inInert).toBe(false)
  await expect(page.getByTestId('market-search').locator('input')).not.toBeFocused()
})

// 总览成交额卡：每个数字元素在单行高度内（不在数字中间折行）；极端大数用专用场景 market-huge。
for (const [name, scenario, width] of [
  ['默认数据 1280', undefined, 1280],
  ['默认数据 390', undefined, 390],
  ['极端大数 1280', 'market-huge', 1280],
  ['极端大数 390', 'market-huge', 390],
] as const) {
  test(`总览成交额卡不折行：${name}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    await login(page, scenario)
    await expect(page.getByTestId('volume-USDT')).toBeVisible()
    for (const q of ['USDT', 'USDC', 'BTC']) {
      const num = page.getByTestId(`volume-${q}`).getByTestId('volume-num')
      const m = await num.evaluate((el) => {
        const lh = parseFloat(getComputedStyle(el).lineHeight)
        const parts = [...el.querySelectorAll('.num-int, .num-frac')].map((p) => ({ tops: [...p.getClientRects()].map((r) => r.top), ws: getComputedStyle(p).whiteSpace }))
        const r = el.getBoundingClientRect()
        const card = el.closest('[data-testid="kpi-volume"]')!.getBoundingClientRect()
        return { h: r.height, lh, parts, right: r.right, cardRight: card.right, ws: getComputedStyle(el).whiteSpace, title: el.getAttribute('title') }
      })
      expect(m.ws).toBe('nowrap')
      expect(m.h).toBeLessThanOrEqual(m.lh + 1)
      for (const p of m.parts) {
        expect(p.ws).toBe('nowrap')
      }
      const tops = m.parts.flatMap((p) => p.tops)
      expect(Math.max(...tops) - Math.min(...tops)).toBeLessThan(m.lh / 2) // 整数与小数的所有片段在同一行（折行会错开约一个行高；字号不同的 top 只差几 px）
      expect(m.right).toBeLessThanOrEqual(m.cardRight + 1) // 不撑破卡片
      expect(m.title).toMatch(/\d/)
    }
    if (scenario === 'market-huge') {
      await expect(page.getByTestId('volume-USDT').getByTestId('volume-num')).toHaveAttribute('title', /^123,456,79/)
    }
    await page.getByTestId('kpi-volume').screenshot({ path: `test-results/volume-card-${scenario ?? 'default'}-${width}.png` })
  })
}

const oiCell = (page: Page, sym: string) => page.locator('[data-testid="market-table"] tbody tr', { has: page.locator('.sym', { hasText: new RegExp(`^${sym}$`) }) }).locator('td[data-label="持仓量（多／空）"]')

test('市场统计：持仓量列按合约号对上交易对、对不上是「—」、精度不一致不合计；展开看分组明细', async ({ page }) => {
  await login(page, undefined, '/market')
  await expect(page.getByTestId('oi-summary')).toHaveText('4 个合约有持仓量')
  await expect(oiCell(page, 'BTC_USDT')).toContainText('2080000 / 2090000')
  await expect(oiCell(page, 'ETH_USDT')).toContainText('各组精度不一致，未合计')
  await expect(oiCell(page, 'AVAX_USDT')).toHaveText('—')
  await expect(page.getByTestId('oi-partial')).toHaveCount(0)
  await page.getByTestId('oi-toggle-BTC_USDT').click()
  await expect(page.getByTestId('oi-line-2')).toContainText('跟随者答复')
  await expect(page.getByTestId('oi-line-1')).toContainText('多 1250000 / 空 1180000')
})

test('市场统计：持仓量大数（超 2^53）不在数字中间折行', async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 })
  await login(page, undefined, '/market')
  const m = await oiCell(page, 'SOL_BTC').getByTestId('oi-value').evaluate((el) => {
    const lh = parseFloat(getComputedStyle(el).lineHeight)
    return { text: el.textContent, ws: getComputedStyle(el).whiteSpace, h: el.getBoundingClientRect().height, lh }
  })
  expect(m.text).toBe('90071992547409930001 / 90071992547409930000')
  expect(m.ws).toBe('nowrap')
  expect(m.h).toBeLessThanOrEqual(m.lh + 1)
})

test('市场统计：部分风控组没取到时写明不是全量；风控暂不支持时具名 PD537，行情照常', async ({ page }) => {
  await login(page, 'oi-partial', '/market')
  await expect(page.getByTestId('oi-partial')).toHaveText('部分风控组未取到，仅为已取到的组合计，不是全量')
  await expect(oiCell(page, 'BTC_USDT')).toContainText('1250000 / 1180000')
  await page.goto('/market?scenario=reads-not-supported')
  await signIn(page)
  await expect(page.getByTestId('oi-summary')).toHaveText('风控暂不支持持仓量读口（PD537）')
  await expect(oiCell(page, 'BTC_USDT')).toHaveText('—')
  expect(await rowSymbols(page)).toHaveLength(14)
})
