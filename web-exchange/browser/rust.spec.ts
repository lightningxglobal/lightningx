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
    await expect(page.locator('#amount')).toBeVisible()
  }
  await page.locator('#amount').fill('1000')
  await page.getByRole('button', { name: 'Transfer USDT' }).click()
  await expect(page.locator('.trade-risk-grid')).toContainText('1000')
  await page.locator('.lx-assets a[href="/trade"]').click()
  await expect(page.locator('#order-price')).toBeVisible()
}
async function order(page: Page, side: string, price: string, qty: string) {
  await page.locator('.trade-side-' + side).click()
  await page.locator('#order-price').fill(price)
  await page.locator('#order-qty').fill(qty)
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
    await expect(a.locator('.lx-list')).toContainText('0 / 2')
    await order(b, 'buy', '99', '1')
    await expect(a.locator('.trade-book')).toContainText('99.00')
    await order(b, 'buy', '100', '1')
    await expect(a.locator('.lx-list')).toContainText('1 / 2')
    await expect(a.locator('.lx-list')).toContainText('partially_filled')
    for (const p of [a, b]) {
      await p.locator('.lx-list').getByRole('button', { name: 'Cancel', exact: true }).click()
      await expect(p.locator('.lx-list')).toContainText('No records')
      await p.getByRole('tab', { name: /Positions/ }).click()
      await expect(p.locator('.lx-list')).toContainText(p === a ? 'short' : 'long')
      await p.getByRole('tab', { name: /Last 20 fills/ }).click()
      await expect(p.locator('.lx-list')).toContainText(p === a ? '0.01 USDT' : '0.05 USDT')
      await expect(p.locator('.trade-risk-grid')).toContainText(p === a ? '999.99' : '999.95')
    }
    expect(errors).toEqual([])
  } finally {
    await Promise.all([a.close(), b.close()])
  }
})
