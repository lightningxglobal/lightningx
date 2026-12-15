import { test, expect, type Page } from '@playwright/test'
import { randomUUID } from 'node:crypto'

// Only run with an isolated, disposable Rust stack and an empty BTC_USDT book.
test.skip(process.env['RUST_TRADING_E2E'] !== '1', 'Requires disposable matching services')

async function fund(page: Page) {
  const email = randomUUID() + '@test.invalid'
  const password = randomUUID()
  await page.goto('/register?next=/assets')
  for (const path of ['register', 'login']) {
    if (path === 'login') await page.goto('/login?next=/assets')
    await page.locator('input[autocomplete=username]').fill(email)
    await page.locator('input[type=password]').fill(password)
    await page.locator('form button[type=submit]').click()
    await expect(page.getByRole('button', { name: 'Transfer', exact: true }).first()).toBeEnabled()
  }
  await page.getByRole('button', { name: 'Transfer', exact: true }).first().click()
  await page.locator('[role=dialog] input[inputmode=decimal]').fill('1000')
  await page.getByRole('button', { name: 'Confirm transfer' }).click()
  await expect(page.locator('.as-stats').first()).toContainText(/1,?000/)
  await page.keyboard.press('Escape')
  await page.locator('a[href="/trade"]').first().click()
  await expect(page.getByTestId('order-form')).toBeVisible()
  await page.getByRole('tab', { name: /Open orders/ }).click()
}
async function order(page: Page, side: string, price: string, qty: string) {
  await page.locator('.trade-side-' + side).click()
  const inputs = page.locator('[data-testid=order-form] input[inputmode=decimal]')
  await inputs.first().fill(price)
  await inputs.last().fill(qty)
  await page.locator('[data-testid=order-form] button[type=submit]').click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Place order' }).click()
}
test('opposite users see their own fills, partial fill, cancel and margin', async ({ context }) => {
  const errors: string[] = []
  const [a, b] = (await Promise.all(
    [1, 2].map(async () => {
      const p = await context.newPage()
      p.on('pageerror', (e) => errors.push(e.message))
      p.on('response', (r) => {
        if (r.status() >= 400) errors.push(r.status() + ' ' + r.url())
      })
      return p
    }),
  )) as [Page, Page]
  try {
    await Promise.all([fund(a), fund(b)])
    await order(a, 'sell', '100', '2')
    const cancel = (p: Page) => p.getByTestId('bottom-panel').getByRole('button', { name: 'Cancel', exact: true })
    await expect(cancel(a)).toBeVisible()
    await order(b, 'buy', '99', '1')
    await expect(a.locator('.trade-book')).toContainText('99.00')
    await order(b, 'buy', '100', '1')
    await expect(a.getByTestId('bottom-panel')).toContainText('Partially filled')
    for (const p of [a, b]) {
      await cancel(p).click()
      await expect(cancel(p)).toHaveCount(0)
      await p.getByRole('tab', { name: 'Positions', exact: false }).first().click()
      await expect(p.getByTestId('bottom-panel')).toContainText(p === a ? 'Short' : 'Long')
      await expect(p.locator('.trade-risk-grid')).toContainText(p === a ? '999.99' : '999.95')
      await p.locator('a[href="/history/orders"]').first().click()
      await p.locator('a[href="/history/fills"]').first().click()
      await expect(p.locator('body')).toContainText(p === a ? '0.01' : '0.05')
    }
    expect(errors).toEqual([])
  } finally {
    await Promise.all([a.close(), b.close()])
  }
})
