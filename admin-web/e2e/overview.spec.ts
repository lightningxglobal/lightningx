import { expect, test, type Page } from '@playwright/test'

// ?scenario=<name> 只在 mock 构建里读一次（见 src/api/mock/index.ts）。
async function login(page: Page, scenario?: string) {
  await page.goto(scenario ? `/?scenario=${scenario}` : '/')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('overview-page')).toBeVisible()
}

test('登录 → 总览：两个风控组卡，各自就绪，子系统矩阵是占位', async ({ page }) => {
  await login(page)
  await expect(page.getByTestId('group-card-1')).toContainText('就绪')
  await expect(page.getByTestId('group-card-2')).toContainText('就绪')
  await expect(page.getByTestId('platform-status')).toContainText('2 / 2 个风控组就绪')
  await expect(page.getByTestId('late-alert')).toHaveCount(0)
  await expect(page.getByTestId('site-matrix')).toContainText('East')
  await expect(page.getByTestId('global-status')).toContainText('风控组 2/2 就绪')
})

test('?scenario=late：红色迟到告警', async ({ page }) => {
  await login(page, 'late')
  const a = page.getByTestId('late-alert')
  await expect(a).toBeVisible()
  await expect(a).toHaveAttribute('role', 'alert')
  await expect(a).toContainText('9000000000000000099')
  await expect(page.getByTestId('global-status')).toHaveAttribute('data-tone', 'bad')
})

test('?scenario=audit_degraded：页头红色横幅', async ({ page }) => {
  await login(page, 'audit_degraded')
  const b = page.getByTestId('audit-degraded-banner')
  await expect(b).toBeVisible()
  await expect(b).toContainText('trading.halt 仍然放行')
})

test('?scenario=unreachable：不可达的组不显示就绪', async ({ page }) => {
  await login(page, 'unreachable')
  await expect(page.getByTestId('group-card-2')).toContainText('不可达')
  await expect(page.getByTestId('group-card-2')).not.toContainText('就绪')
})

test('?scenario=down：显示「与后台失联」，不显示陈旧「就绪」', async ({ page }) => {
  await login(page, 'down')
  await expect(page.getByTestId('overview-error')).toBeVisible()
  await expect(page.getByTestId('global-status')).toContainText('与后台失联')
  await expect(page.locator('body')).not.toContainText('就绪')
  await expect(page.getByTestId('refresh-error')).toContainText('后台不可达')
})

test('?scenario=2013：回登录页', async ({ page }) => {
  await page.goto('/?scenario=2013')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('login-page')).toBeVisible()
})

test('?scenario=slow：先 Skeleton 再内容', async ({ page }) => {
  await page.goto('/?scenario=slow')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('overview-loading')).toBeVisible()
  await expect(page.getByTestId('group-card-1')).toBeVisible()
})

test('?scenario=flaky：先成功再失败 → 保留旧数据并灰显，标上次成功时间与原因，状态条失联', async ({ page }) => {
  await login(page, 'flaky')
  await expect(page.getByTestId('group-card-1')).toContainText('就绪')
  const last = await page.getByTestId('refresh-last').innerText()
  await expect(page.getByTestId('overview-content')).toHaveAttribute('data-stale', 'false')
  await page.getByTestId('refresh-now').click()
  await expect(page.getByTestId('overview-content')).toHaveAttribute('data-stale', 'true')
  await expect(page.getByTestId('group-card-1')).toBeVisible() // 旧数据还在
  await expect(page.getByTestId('overview-inner')).toHaveAttribute('aria-hidden', 'true')
  await expect(page.getByTestId('refresh-last')).toHaveText(last) // 仍是上次成功的时间
  await expect(page.getByTestId('refresh-error')).toContainText('原因：后台不可达')
  await expect(page.getByTestId('global-status')).toContainText('与后台失联')
})

test('?scenario=halt：状态条是警示色而不是红', async ({ page }) => {
  await login(page, 'halt')
  await expect(page.getByTestId('platform-status')).toContainText('有平台级停止')
  await expect(page.getByTestId('global-status')).toHaveAttribute('data-tone', 'warn')
})

test('顶栏主题按钮：点一下 data-theme 变化，刷新后保持；aria-label 写明当前态', async ({ page }) => {
  await login(page)
  const btn = page.getByTestId('theme-toggle')
  await expect(btn).toHaveAttribute('aria-label', /^当前：(浅色|深色)，点击切换$/)
  const before = await page.locator('html').getAttribute('data-theme')
  await btn.focus()
  await page.keyboard.press('Enter') // 键盘可操作
  const after = await page.locator('html').getAttribute('data-theme')
  expect(after === 'dark' || after === 'light').toBe(true)
  expect(after).not.toBe(before)
  await page.reload()
  await expect(page.locator('html')).toHaveAttribute('data-theme', after as string)
})

test('头像菜单：切语言、切主题；侧栏图标不可读（装饰性）而链接有名称', async ({ page }) => {
  await login(page)
  await page.getByTestId('operator-menu-button').click()
  await page.getByTestId('theme-option-dark').click()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await page.getByTestId('locale-option-en').click()
  await expect(page.getByTestId('side-nav')).toContainText('Trading & instruments')
  await expect(page.locator('html')).toHaveAttribute('lang', 'en')
  const hidden = await page.locator('[data-testid="side-nav"] a.item svg').evaluateAll((els) => els.every((e) => e.getAttribute('aria-hidden') === 'true'))
  expect(hidden).toBe(true)
  await expect(page.getByRole('link', { name: 'Overview' })).toBeVisible()
})

test('关键指标卡：late 场景迟到卡整卡红底，侧栏总览带迟到角标', async ({ page }) => {
  await login(page, 'late')
  await expect(page.getByTestId('kpi-ready')).toContainText('2')
  await expect(page.getByTestId('kpi-late')).toHaveAttribute('data-bad', 'true')
  await expect(page.getByTestId('nav-late-badge')).toContainText('1')
  await expect(page.getByTestId('pending-table').locator('tr[data-tone="bad"]')).toHaveCount(1)
})

test('窄屏 390：顶栏单行，主题按钮与头像都在，抽屉导航能开', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await login(page)
  const h = await page.getByTestId('top-bar').evaluate((e) => e.getBoundingClientRect().height)
  expect(h).toBeLessThan(70)
  await expect(page.getByTestId('theme-toggle')).toBeVisible()
  await expect(page.getByTestId('operator-menu-button')).toBeVisible()
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)
  expect(overflow).toBe(false)
  await page.getByTestId('menu-toggle').click()
  await expect(page.getByTestId('nav-drawer')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('nav-drawer')).toHaveCount(0)
})

for (const width of [390, 360]) {
  test(`窄屏 ${width}：全部异常场景下迟到与审计降级 chip 都可见且在状态条内；正常场景顶栏单行`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 })
    await login(page)
    const normalH = await page.getByTestId('top-bar').evaluate((e) => e.getBoundingClientRect().height)
    expect(normalH).toBeLessThan(70)
    await page.goto('/?scenario=all')
    await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
    await page.getByTestId('password-input').locator('input').fill('demo-password')
    await page.getByTestId('submit').click()
    await expect(page.getByTestId('overview-page')).toBeVisible()
    const strip = page.getByTestId('global-status')
    await expect(strip).toContainText('审计降级')
    const sb = await strip.boundingBox()
    for (const text of ['条迟到', '审计降级', '平台停止', '风控组 1/2 就绪']) {
      const chip = strip.locator('.chip', { hasText: text })
      await expect(chip).toBeVisible()
      const b = await chip.boundingBox()
      expect(b && sb && b.x + b.width <= sb.x + sb.width + 0.5).toBe(true)
      expect(b && sb && b.x >= sb.x - 0.5).toBe(true)
    }
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)
    expect(overflow).toBe(false)
  })
}

test('?scenario=state-other：总览与交易控制页把 <other> 显示成「其他管理员」', async ({ page }) => {
  await login(page, 'state-other')
  const card = page.getByTestId('group-card-1')
  await expect(card).toContainText('其他管理员')
  await expect(card).not.toContainText('<other>')
  await expect(page.getByTestId('scope-pending')).toContainText('仅统计您可见的待办')
  await page.getByRole('link', { name: /交易控制/ }).first().click()
  const panel = page.getByTestId('danger-status')
  await expect(panel).toContainText('其他管理员')
  await expect(panel).not.toContainText('<other>')
})

test('待办与意图页：看到待办 → 取消 → 列表更新（mock）', async ({ page }) => {
  await login(page, 'pending')
  await page.getByTestId('side-nav').locator('a[href="/pending"]').click()
  await expect(page.getByTestId('pending-scope-note')).toContainText('仅显示您可见的待办')
  await expect(page.getByTestId('pending-list')).toContainText('9000000000000000101')
  await page.getByTestId('cancel-9000000000000000101').click()
  await page.getByTestId('field-ref').locator('input').fill('INC-42')
  await page.getByTestId('field-reason').locator('textarea').fill('不再需要')
  await page.getByTestId('danger-confirm-input').locator('input').fill('9000000000000000101')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('已取消')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('pending-empty')).toBeVisible()
})
