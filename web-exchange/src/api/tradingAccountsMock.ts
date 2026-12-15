// 交易账户的模拟后端（只给开发用）：在 api/mockFetch.ts 的外壳里登记 /subaccounts，并让账户模拟层的
// 刷新认 account_id（换出所选账户的令牌）。令牌与用户来自账户模拟层（accountMock.ts），所以要同时开着账户模拟。
// 规则按 docs/specs/trading-accounts.md：每用户最多 20 个（含主账户）、创建幂等、目标不属于本人与不存在是同一个错误、
// 交易账户之间不允许转账（没有账户间划转）。状态只在内存里，整页刷新即重置。
import { V1 } from '../apiPaths'
import { mockSessionOf, setMockSwitchHook } from './accountMock'
import { MAX_TRADING_ACCOUNTS } from './subaccounts'
import { registerMockRoute, type MockReply, type MockRequest } from './mockFetch'

interface MockAccount { id: string; label: string | null; isMain: boolean; createdAt: string }

interface UserAccounts {
  accounts: MockAccount[]
}

let users = new Map<string, UserAccounts>()
let nextId = 2147490000n
let replays = new Map<string, { sig: string; account: MockAccount }>()

const err = (status: number, code: number, msg: string, retry = 'RETRY_NEVER'): MockReply => ({
  status, body: { err_code: code, err_msg: msg, retry, retry_after_ms: '0', request_id: `mock-${status}`, data: null },
})
const wire = (a: MockAccount) => ({ account_id: a.id, label: a.label ?? undefined, is_main: a.isMain, created_at: a.createdAt })

function seed(username: string, mainId: string): UserAccounts {
  const accounts: MockAccount[] = [{ id: mainId, label: null, isMain: true, createdAt: '2026-11-01T08:00:00Z' }]
  if (username === 'demo') {
    for (const [id, label] of [['2147483701', 'Swing'], ['2147483702', 'Scalp']] as const) accounts.push({ id, label, isMain: false, createdAt: '2026-11-08T08:00:00Z' })
  }
  return { accounts }
}

function userOf(r: MockRequest): { name: string; data: UserAccounts; session: { accountId: string } } | MockReply {
  const s = mockSessionOf(r.headers)
  if (s === null) return err(401, 2009, '未登录或会话已失效')
  let data = users.get(s.username)
  if (data === undefined) { data = seed(s.username, s.mainAccountId); users.set(s.username, data) }
  return { name: s.username, data, session: s }
}
const isReply = (v: unknown): v is MockReply => typeof v === 'object' && v !== null && 'status' in v

function handle(r: MockRequest): MockReply | null {
  const route = `${r.method} ${r.path.slice(V1.length)}`
  if (route === 'GET /subaccounts') {
    const u = userOf(r)
    return isReply(u) ? u : { status: 200, body: { accounts: u.data.accounts.map(wire) } }
  }
  if (route === 'POST /subaccounts') {
    const u = userOf(r)
    if (isReply(u)) return u
    const key = r.headers.get('Idempotency-Key') ?? ''
    if (key === '') return err(422, 1001, '需要 Idempotency-Key')
    if (Object.keys(r.body).some((k) => k !== 'label')) return err(422, 1001, '请求体含未知字段')
    const label = r.body['label']
    if (label !== undefined && (typeof label !== 'string' || Array.from(label).length > 32 || label.trim() === '')) return err(422, 1001, '备注名不合格')
    const sig = JSON.stringify(r.body)
    const replay = replays.get(`${u.name}:${key}`)
    if (replay !== undefined) return replay.sig === sig ? { status: 200, body: wire(replay.account) } : err(409, 6002, '幂等键被另一次请求用过', 'RETRY_AFTER_OWN_ACTION')
    if (u.data.accounts.length >= MAX_TRADING_ACCOUNTS) return err(409, 6002, '交易账户数量已达上限', 'RETRY_AFTER_OWN_ACTION')
    const account: MockAccount = { id: (nextId++).toString(), label: typeof label === 'string' ? label : null, isMain: false, createdAt: new Date().toISOString() }
    u.data.accounts.push(account)
    replays.set(`${u.name}:${key}`, { sig, account })
    return { status: 200, body: wire(account) }
  }
  return null
}

/** 测试用：回到初始状态。 */
export function resetTradingAccountsMock(): void {
  users = new Map()
  nextId = 2147490000n
  replays = new Map()
}

export function installTradingAccountsMock(opts: { delayMs?: number } = {}): () => void {
  resetTradingAccountsMock()
  setMockSwitchHook((username, accountId, mainAccountId) => {
    let data = users.get(username)
    if (data === undefined) { data = seed(username, mainAccountId); users.set(username, data) }
    return data.accounts.some((a) => a.id === accountId)
  })
  const off = registerMockRoute({
    name: 'trading-accounts',
    match: (path) => path === `${V1}/subaccounts`,
    delayMs: opts.delayMs ?? 250,
    handle,
  })
  return () => { off(); setMockSwitchHook(null) }
}
