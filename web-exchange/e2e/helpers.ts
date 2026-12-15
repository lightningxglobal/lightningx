import { randomBytes, randomUUID } from 'node:crypto'
import { expect, test as base, type APIRequestContext, type Page } from '@playwright/test'

export const PASSWORD = 'pw_e2e_12345678'

export interface Account {
  username: string
  token: string
  accountId: string
}

/**
 * 每个用例用自己的新账户（用户名 3–32 位字母数字下划线）。
 * 拆分拓扑（playwright.split.config.ts）的 riskd 是真风控：注册后从 splitdev 的开发入金接口拿余额；
 * matchd 模式没有这个接口（MATCHING_FAUCET 不存在），不调。
 */
export async function newAccount(request: APIRequestContext, prefix = 'e2e'): Promise<Account> {
  const username = `${prefix}_${randomBytes(4).toString('hex')}`
  const reg = await request.post('/api/v1/auth/register', { headers: { 'Idempotency-Key': randomUUID() }, data: { username, password: PASSWORD, email: `${username.toLowerCase()}@example.com` } })
  expect(reg.ok(), `注册 ${username}`).toBe(true)
  const { account_id: accountId } = (await reg.json()) as { account_id: string }
  const faucet = process.env['MATCHING_FAUCET']
  if (faucet) {
    const funded = await request.post(`${faucet}/fund`, { data: { account_id: accountId } })
    expect(funded.status(), `入金 ${username}`).toBe(204)
  }
  const login = await request.post('/api/v1/auth/login', { data: { username, password: PASSWORD } })
  expect(login.ok(), `登录 ${username}`).toBe(true)
  const body = (await login.json()) as { token: string }
  return { username, token: body.token, accountId }
}

/** 入口地址：登录页，登录后回到 BTC_USDT 的交易页（现有用例都从交易页开始）。 */
export const LOGIN_THEN_TRADE = '/login?next=%2Ftrade%2FBTC_USDT'

/** 顶栏的连接指示。用例在固定的测试语言（英文，见 playwright.config.ts 的 locale）下按文案断言。 */
export const connStatus = (page: Page) => page.getByTestId('conn-status')

/** 走界面登录（表单 -> 交易页），等到连接建立。 */
export async function loginUi(page: Page, username: string): Promise<void> {
  await page.goto(LOGIN_THEN_TRADE)
  await page.getByLabel('Username').fill(username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(connStatus(page)).toHaveText('Connected')
}

/** 退出在顶栏的账户菜单里。 */
export async function logoutUi(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Account menu' }).click()
  await page.getByRole('menuitem', { name: 'Log out' }).click()
}

/** 下单表单。价格/数量框用 label 找：React 没写 type 属性，`input[type=text]` 匹配不到。 */
export function orderForm(page: Page) {
  return {
    side: (name: 'Buy' | 'Sell') => page.getByRole('button', { name, exact: true }),
    // exact：数字输入框的加减按钮的名字里也含这两个词（「Increase Price (USDT)」）
    price: page.getByLabel('Price (USDT)', { exact: true }),
    qty: page.getByLabel('Quantity', { exact: true }),
    submit: (label: 'Buy BTC' | 'Sell BTC') => page.getByRole('button', { name: label, exact: true }),
  }
}

/** 点提交并在下单前确认弹窗里确认（确认默认开；本地校验不过时没有弹窗，那种用例直接点提交按钮）。 */
export async function submitOrder(page: Page, label: 'Buy BTC' | 'Sell BTC'): Promise<void> {
  await orderForm(page).submit(label).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Place order' }).click()
}

/**
 * 切方向并等提交按钮文案真的变了再继续：点开关会触发重渲染，
 * 紧接着的填表/提交会打在旧 DOM 上。
 */
export async function chooseSide(page: Page, side: 'Buy' | 'Sell'): Promise<void> {
  const f = orderForm(page)
  await f.side(side).click()
  await expect(f.submit(`${side} BTC`)).toBeVisible()
}

const KNOWN_MISSING_STATS = new Set(['/api/v1/market/ticker', '/api/v1/market/index', '/api/v1/market/funding'])
// 交易页登录后取账户余额、仓位与风险参数：单进程拓扑（matchd）没有账户读口，得 404/1017（规划 7.4 的预期降级：
// 风险条显示「—」、仓位页签显示「本环境未开启」）。资产页与账本页读同一份余额与账本，账本同样没有（没有 ledgerproj）。
// 只放行这四个路径；将来 e2e 拓扑带账户读口与账本时，这条登记应当删掉。
const KNOWN_MISSING_ACCOUNT = new Set(['/api/v1/balance', '/api/v1/positions', '/api/v1/risk-params', '/api/v1/ledger'])
// 交易账户默认开启，登录后探测一次 GET /api/v1/subaccounts：单进程 matchd 没有这条路由。只放行 GET（POST 创建得 404 仍算问题）。
const KNOWN_MISSING_GET = new Set(['/api/v1/subaccounts'])

/** 在 console 出现 error / 页面抛异常 / 接口返回 4xx5xx 时让用例失败（视为不该发生的事）。 */
export const test = base.extend<{ problems: string[] }>({
  problems: [
    async ({ page }, use) => {
      const problems: string[] = []
      const lastMethod = new Map<string, string>() // 浏览器的 404 控制台行不带方法：按「该地址最近一次请求的方法」判断
      page.on('request', (r) => { lastMethod.set(r.url(), r.method()) })
      page.on('console', (m) => {
        // 冷启动没有刷新 cookie：页面先调 POST /api/v1/auth/refresh，网关按设计回 401/2009（登录页）。
        // 浏览器会为这一个 4xx 打一行 console.error；只放行这一个请求，其它 4xx/5xx 仍然算问题。
        if (m.type() === 'error' && m.text().includes('401') && new URL(m.location().url || 'x:').pathname === '/api/v1/auth/refresh') return
        // 行情条首屏取 24 小时行情的三个 REST 快照：单进程拓扑（matchd）没有公共行情网关，它们得 404（规划 7.4 的预期降级，
        // 行情条显示「—」）。浏览器为每个 404 打一行 console.error；只放行这三个路径，其它 404 仍算问题。
        // 将来 e2e 拓扑带公共行情网关（或 matchd 提供这三个接口）时，这条登记应当删掉。
        if (m.type() === 'error' && m.text().includes('404') && KNOWN_MISSING_STATS.has(new URL(m.location().url || 'x:').pathname)) return
        // 单进程 matchd 没有公共行情网关的币种目录。拆分拓扑中仍把这个 404 当作失败。
        if (m.type() === 'error' && m.text().includes('404') && !process.env['MATCHING_FAUCET'] && new URL(m.location().url || 'x:').pathname === '/api/v1/market/currency' && lastMethod.get(m.location().url) === 'GET') return
        if (m.type() === 'error' && m.text().includes('404') && KNOWN_MISSING_GET.has(new URL(m.location().url || 'x:').pathname) && lastMethod.get(m.location().url) === 'GET') return
        if (m.type() === 'error' && m.text().includes('404') && KNOWN_MISSING_ACCOUNT.has(new URL(m.location().url || 'x:').pathname)) return
        if (m.type() === 'error') problems.push(`console.error: ${m.text()} [${m.location().url}]`)
      })
      page.on('pageerror', (e) => problems.push(`pageerror: ${String(e)}`))
      await use(problems)
    },
    { auto: true },
  ],
})

export { expect }
