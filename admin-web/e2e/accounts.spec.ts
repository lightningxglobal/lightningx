import { expect, test, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'

// 账户与用户页（docs/specs/admin-web.md §5.1／§7）。?scenario=<name> 只在 mock 构建里生效。
async function login(page: Page, token: string, scenario?: string) {
  await page.goto(scenario ? `/?scenario=${scenario}` : '/')
  await page.getByTestId('name-input').locator('input').fill(token)
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
}
async function toAccounts(page: Page) {
  await page.getByTestId('side-nav').locator('a[href="/accounts"]').click()
  await expect(page.getByTestId('accounts-page')).toBeVisible()
  await expect(page.getByTestId('status-group-1')).toBeVisible()
}
async function fillReason(page: Page, ref: string, reason: string) {
  await page.getByTestId('field-ref').locator('input').fill(ref)
  await page.getByTestId('field-reason').locator('textarea').fill(reason)
}
async function shot(page: Page, name: string) {
  const dir = process.env['SHOT_DIR']
  if (!dir) return
  mkdirSync(dir, { recursive: true })
  await page.screenshot({ path: join(dir, name) })
}

test('account-admin：冻结用户——输错用户号不能提交，输对提交；随后解冻并出现「去清除账户标志」', async ({ page }) => {
  await login(page, 'mock:account-admin')
  await toAccounts(page)
  await shot(page, 'step9a-accounts.png')
  await page.getByTestId('open-freezeUser').click()
  await expect(page.getByTestId('danger-dialog')).toBeVisible()
  await expect(page.getByTestId('danger-dialog').getByTestId('flags-forbidden')).toContainText('当前角色无权读取（需要 risk.read）')
  await page.getByTestId('field-user').locator('input').fill('4242')
  await fillReason(page, 'INC-88', '凭据被盗，先冻结再核对')
  await expect(page.getByTestId('danger-impact')).toContainText('冻结该用户全部账户')
  await page.getByTestId('danger-confirm-input').locator('input').fill('4241')
  await expect(page.getByTestId('danger-submit')).toBeDisabled()
  await page.getByTestId('danger-confirm-input').locator('input').fill('4242')
  await expect(page.getByTestId('danger-submit')).toBeEnabled() // 读不到账户标志不阻塞提交
  await expect(page.getByTestId('danger-request')).toContainText('POST /api/pri/v1/admin/users/4242/freeze')
  if (process.env['SHOT_DIR']) {
    await page.locator('[role="dialog"]').evaluate((e) => {
      e.scrollTop = 0
    })
    await page.waitForTimeout(400) // 等弹出动画结束再截图
  }
  await shot(page, 'step9a-freeze.png')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('全部确认')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('danger-dialog')).toHaveCount(0)

  await page.getByTestId('open-unfreezeUser').click()
  await expect(page.getByTestId('unfreeze-notice')).toContainText('账户标志需逐个账户另行清除')
  await page.getByTestId('field-user').locator('input').fill('4242')
  await fillReason(page, 'CASE-7', '合规核实通过')
  await page.getByTestId('danger-confirm-input').locator('input').fill('4242')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('unfreeze-done')).toContainText('用户 4242 的身份已恢复')
  await page.getByTestId('go-clear-flags').click()
  await expect(page.getByTestId('field-flags')).toContainText('一个都没勾：将清除')
  await expect(page.getByTestId('danger-request')).toContainText('"flags": []')
})

test('?scenario=write-freeze-partial：身份已冻结但账户没打标志（unknown_group），专属告警与人工处置', async ({ page }) => {
  await login(page, 'mock:account-admin', 'write-freeze-partial')
  await toAccounts(page)
  await page.getByTestId('open-freezeUser').click()
  await page.getByTestId('field-user').locator('input').fill('4242')
  await fillReason(page, 'INC-88', '凭据被盗')
  await page.getByTestId('danger-confirm-input').locator('input').fill('4242')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('freeze-partial')).toContainText('身份已冻结，但有账户落在后台不服务的风控组')
  await expect(page.getByTestId('danger-result')).toContainText('状态未知，身份可能已冻结')
  await expect(page.getByTestId('danger-result')).not.toContainText('未发出')
  await expect(page.getByTestId('danger-advice')).toContainText('需要人工处理')
  await expect(page.getByTestId('unresolved-count')).toContainText('有 1 条未决请求')
})

test('account-admin：设置限制标志遇 6006（write-6006）：有更新的待办，请重新读取后再提交', async ({ page }) => {
  await login(page, 'mock:account-admin', 'write-6006')
  await toAccounts(page)
  await page.getByTestId('open-setAccountStatus').click()
  await page.getByTestId('field-account').locator('input').fill('9001')
  await page.getByTestId('field-group').locator('input').fill('1')
  await page.getByTestId('flag-no-trade').check()
  await fillReason(page, 'CHG-1044', 'fraud review')
  await page.getByTestId('danger-confirm-input').locator('input').fill('9001')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('result-stale_version')).toContainText('有更新的待办，请重新读取后再提交')
  await expect(page.getByTestId('danger-result')).not.toContainText('会换新键')
})

test('risk-reader：账户页没有任何档位，进 forbidden，看不到写入口', async ({ page }) => {
  await login(page, 'mock:risk-reader')
  await expect(page.getByTestId('side-nav').locator('a[href="/accounts"]')).toHaveCount(0)
  await expect(page.getByTestId('nav-disabled-accounts')).toHaveCount(0)
  await page.evaluate(() => {
    history.pushState({}, '', '/accounts')
    dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('forbidden-page')).toContainText('当前角色已隐藏该功能')
  await expect(page.locator('[data-testid^="open-"]')).toHaveCount(0)
})

test('account-admin 加 risk-reader：读到账户标志，影响说明写出账户数', async ({ page }) => {
  await login(page, 'mock:account-admin,risk-reader')
  await toAccounts(page)
  await page.getByTestId('open-freezeUser').click()
  await page.getByTestId('field-user').locator('input').fill('4244')
  await expect(page.getByTestId('flags-account-9002')).toContainText('风控组不可达')
  await expect(page.getByTestId('danger-impact')).toContainText('冻结该用户全部 2 个账户')
})

test('tier-pinner：读等级 → 固定为 12 → 重读已固定；固定表单键入账户号才能提交；取消固定后恢复', async ({ page }) => {
  await login(page, 'mock:tier-pinner')
  await page.getByTestId('side-nav').locator('a[href="/accounts"]').click()
  await expect(page.getByTestId('section-tier')).toBeVisible()
  await expect(page.locator('[data-testid="open-freezeUser"]')).toHaveCount(0)
  await page.getByTestId('tier-account').locator('input').fill('9002')
  await page.getByTestId('tier-load').click()
  await expect(page.getByTestId('tier-current')).toHaveText('3')
  await page.getByTestId('open-pinTier').click()
  await page.getByTestId('field-tier-value').locator('select').selectOption('12')
  await fillReason(page, 'INC-310', '做市商协议')
  await page.getByTestId('danger-confirm-input').locator('input').fill('9003')
  await expect(page.getByTestId('danger-submit')).toBeDisabled()
  await page.getByTestId('danger-confirm-input').locator('input').fill('9002')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('tier-applied')).toContainText('已固定，当前等级 12')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('tier-current')).toHaveText('12')
  await expect(page.getByTestId('tier-pin-record')).toContainText('mock-tier-pinner')
  await page.getByTestId('open-unpinTier').click()
  await fillReason(page, 'INC-311', '协议结束')
  await page.getByTestId('danger-confirm-input').locator('input').fill('9002')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('tier-applied')).toContainText('已取消固定，当前等级 3')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('tier-current')).toHaveText('3')
})

test('account-admin：账户与用户页的「强平进行中」直接读到清单，点「重试强平」后该行变进行中', async ({ page }) => {
  await login(page, 'mock:account-admin')
  await toAccounts(page)
  await expect(page.getByTestId('liq-row-9002-0')).toContainText('卡住')
  await page.getByTestId('liq-retry-9002-0').click()
  await expect(page.getByTestId('retry-target')).toContainText('全仓池')
  await fillReason(page, 'INC-7', '卡住的强平')
  await page.getByTestId('danger-confirm-input').locator('input').fill('9002:0')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('全部确认')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('liq-row-9002-0')).toContainText('进行中')
})
