import { ApiError, ERR_FORBIDDEN, type AdminApi } from '../client.ts'
import type { AccountReadResponse, GroupResult, OpenInterestResponse, ReadListResponse, SystemAccountResult, WriteResponse } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 风控与账户服务只读口、强平重试的有状态 mock（对应 internal/adminapi/readports.go；仅 mock 构建引用）。
// 行是下游原样的 JSON（契约 §2／§3 的字段），数值是整数串＋scale。
// 场景（?scenario=）：reads-not-supported｜reads-unauthorized｜reads-unknown｜reads-unavailable｜reads-not-configured｜reads-truncated，
// 作用于全部八个读口＋持仓量汇总；oi-partial 只作用于持仓量汇总（风控组 2 读不到、partial:true）；强平重试：重试后该行变「进行中」；找不到的池得 502/9006（failed:unknown_request，终局）。

export const READ_SCENARIOS = ['reads-not-supported', 'reads-unauthorized', 'reads-unknown', 'reads-unavailable', 'reads-not-configured', 'reads-truncated', 'oi-partial'] as const
export type ReadScenario = (typeof READ_SCENARIOS)[number]

type Row = Record<string, unknown>
interface Liq {
  account: string
  instrument: string
  state: string
  attempts: string
  last_error: string
  started_at: string
}

const NOW = Date.parse('2026-11-23T01:00:00.000Z')
const ago = (ms: number): string => new Date(NOW - ms).toISOString()

const MARKS: Record<string, Row[]> = {
  '1': [
    { instrument: '1', mark_price: '6512345', scale: 2, source: 'index', updated_at: ago(1200), stale: false },
    { instrument: '3', mark_price: '347275', scale: 2, source: 'index', updated_at: ago(800), stale: false },
    { instrument: '6', mark_price: '147800', scale: 3, source: 'index', updated_at: ago(600000), stale: true },
  ],
  '2': [{ instrument: '6', mark_price: '147800', scale: 3, source: 'index', updated_at: ago(900), stale: false }],
}
const RESIDUE: Record<string, Row[]> = { '1': [{ asset: 'USDT', amount: '1234567', scale: 6, since: ago(26 * 3600000), instruments: ['1', '3'] }] }
const STUCK: Record<string, Row[]> = {
  '1': [
    { account: '9001', order_ref: 'o-7781', asset: 'USDT', amount: '250000000', scale: 6, since: ago(3 * 3600000), reason: 'fill_lost' },
    { account: '9003', order_ref: 'o-7790', asset: 'USDT', amount: '75500000', scale: 6, since: ago(90 * 60000), reason: 'cancel_unconfirmed' },
  ],
}
const ACCOUNTS: Record<string, { user: string; group: string }> = { '9001': { user: '1001', group: '1' }, '9002': { user: '1002', group: '1' }, '9004': { user: '1003', group: '2' } }
const FUND_REQUESTS: Row[] = [
  ['withdraw', '9001', 'USDT', '100000000', 6],
  ['withdraw', '9002', 'USDT', '2500000000', 6],
  ['transfer_out', '9003', 'USDT', '30000000', 6],
  ['withdraw', '9004', 'BTC', '50000', 8],
  ['transfer_out', '9021', 'USDT', '5000000', 6],
].map((f, i) => ({ request_id: `fr-${1001 + i}`, kind: f[0], account: f[1], asset: f[2], amount: f[3], scale: f[4], state: 'pending', block_close: i === 0, alarm: i === 0 ? 'duplicate_ledger_entries' : '', created_at: ago((i + 1) * 3600000), ref: `REQ-${40 + i}` }))
const PAGE = 3

// 持仓量汇总：两个风控组各三个合约（合约号与公共合约表 mock 一致）。
// 合约 1 两组精度相同（有总计）；合约 3 两组精度不同（scale_mismatch，不给总计）；合约 6 只有组 1（小数点形式）；合约 7 只有组 2（超 2^53 的大数）。
// 同一合约各组用同一种形式（原始整数或带小数点），与 adminapid 的要求一致；组 2 是跟随者答的（follower:true）。
const OI_G1 = [
  { instrument: '1', long: '1250000', short: '1180000', scale: '2', accounts: '312' },
  { instrument: '3', long: '503000', short: '498500', scale: '2', accounts: '120' },
  { instrument: '6', long: '12345.678', short: '9876.5', scale: '3', accounts: '45' },
]
const OI_G2 = [
  { instrument: '1', long: '830000', short: '910000', scale: '2', accounts: '208' },
  { instrument: '3', long: '77000', short: '81000', scale: '4', accounts: '31' },
  { instrument: '7', long: '90071992547409930001', short: '90071992547409930000', scale: '7', accounts: '9' },
]
const OI_TOTALS: OpenInterestResponse['totals'] = [
  { instrument: '1', long: '2080000', short: '2090000', scale: '2', groups: '2' },
  { instrument: '3', groups: '2', scale_mismatch: true },
  { instrument: '6', long: '12345.678', short: '9876.5', scale: '3', groups: '1' },
  { instrument: '7', long: '90071992547409930001', short: '90071992547409930000', scale: '7', groups: '1' },
]

export interface ReadsMockDeps {
  scenario: string
  who: () => { operator: string; permissions: ReadonlySet<string> }
}

type Methods = Pick<
  AdminApi,
  'getOpenInterest' | 'riskMarkPrices' | 'riskLiquidations' | 'riskFundingResidual' | 'getCommissionBalances' | 'riskInsuranceLedger' | 'riskStuckReservations' | 'getAccount' | 'getAccountBalances' | 'listFundRequests' | 'listSystemAccounts' | 'retryLiquidation'
>

export function createReadsMock(deps: ReadsMockDeps): Methods & { noteSystemAccount(r: SystemAccountResult): void } {
  const liqs = new Map<string, Liq[]>([
    [
      '1',
      [
        { account: '9002', instrument: '0', state: 'stuck', attempts: '5', last_error: 'mark_stale', started_at: ago(40 * 60000) },
        { account: '9002', instrument: '6', state: 'in_progress', attempts: '1', last_error: '', started_at: ago(10 * 60000) },
        { account: '9003', instrument: '3', state: 'queued', attempts: '0', last_error: '', started_at: ago(20000) },
      ],
    ],
    ['2', [{ account: '9004', instrument: '6', state: 'stuck', attempts: '9', last_error: 'fund_floor', started_at: ago(2 * 3600000) }]],
  ])
  const sysAccts: Row[] = [{ account: '7500', account_group_id: '6999', kind: 'insurance_fund', purpose: 'insurance', risk_group: '1', label: 'ins-usdt', status: 'open' }]
  const seen = new Map<string, { digest: string; resp?: WriteResponse; fail?: ApiError }>()

  const need = (p: string): void => {
    if (!deps.who().permissions.has(p)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
  }
  const named = (): Pick<ReadListResponse, 'status' | 'unavailable'> | null => {
    switch (deps.scenario) {
      case 'reads-not-supported':
        return { status: 'not_supported' }
      case 'reads-unauthorized':
        return { status: 'unauthorized' }
      case 'reads-unknown':
        return { status: 'unknown' }
      case 'reads-not-configured':
        return { status: 'not_configured' }
      case 'reads-unavailable':
        return { status: 'unavailable', unavailable: 'warming_up' }
      default:
        return null
    }
  }
  const list = (perm: string, group: string | undefined, rows: Row[], paged: boolean, cursor?: string, limit?: string): ReadListResponse => {
    need(perm)
    const n = named()
    const base = group === undefined ? {} : { group }
    if (n) return { ...base, ...n, ...(n.status === 'unavailable' ? { as_of: '8812001', source: 'riskd-1' } : {}) }
    const out: ReadListResponse = { ...base, status: 'ok', as_of: '8812001', source: group === undefined ? 'accountd-dev' : `riskd-g${group}` }
    if (paged) {
      const start = cursor !== undefined && /^c\d{1,6}$/.test(cursor) ? Math.min(rows.length, cursorIndex(cursor)) : 0
      const asked = limit !== undefined && /^[1-9]\d{0,5}$/.test(limit) ? limitValue(limit) : PAGE
      const size = Math.min(PAGE, asked)
      const end = start + size
      out.items = structuredClone(rows.slice(start, end))
      if (end < rows.length) out.next_cursor = `c${end}`
    } else {
      out.items = structuredClone(rows)
      out.limit_max = '5000'
      out.truncated = deps.scenario === 'reads-truncated'
    }
    return out
  }
  const account = (perm: string, a: string, balances: boolean): AccountReadResponse => {
    need(perm)
    const n = named()
    if (n) return { account: a, ...n }
    const info = ACCOUNTS[a]
    if (!info) throw err(422, 1001, 'account_not_found: accountd has no such account')
    const base: AccountReadResponse = { account: a, status: 'ok', as_of: '8812001', source: 'accountd-dev' }
    if (balances) {
      return { ...base, balances: [{ asset: 'USDT', available: '1000009002000', restricted: a === '9004' ? '50000000' : '0', scale: 6 }, { asset: 'BTC', available: '150000', restricted: '0', scale: 8 }] }
    }
    return { ...base, user_id: info.user, group: info.group, kind: 'trading', account_status: 'open' }
  }

  return {
    async getOpenInterest() {
      need('state.read')
      const n = named()
      const asOf = ago(1500)
      if (n) {
        const g = (group: string) => ({ group, ...n })
        return { status: n.status, groups: [g('1'), g('2')], totals: [], partial: true, as_of: asOf }
      }
      const g1 = { group: '1', status: 'ok' as const, as_of: ago(1200), source: 'riskd-g1', items: structuredClone(OI_G1) }
      if (deps.scenario === 'oi-partial') {
        return { status: 'ok', groups: [g1, { group: '2', status: 'unavailable', unavailable: 'timeout' }], totals: OI_G1.map(({ instrument, long, short, scale }) => ({ instrument, long, short, scale, groups: '1' })), partial: true, as_of: asOf }
      }
      const g2 = { group: '2', status: 'ok' as const, as_of: ago(2400), source: 'riskd-g2-follower', follower: true, items: structuredClone(OI_G2) }
      return { status: 'ok', groups: [g1, g2], totals: structuredClone(OI_TOTALS), partial: false, as_of: asOf }
    },
    async riskMarkPrices(group) {
      return list('risk.read', group, MARKS[group] ?? [], false)
    },
    async riskLiquidations(group, page) {
      return list('state.read', group, (liqs.get(group) ?? []).map((l) => ({ account: l.account, instrument: l.instrument, group, state: l.state, started_at: l.started_at, attempts: l.attempts, last_error: l.last_error })), true, page?.cursor, page?.limit)
    },
    async riskFundingResidual(group) {
      return list('risk.read', group, RESIDUE[group] ?? [], false)
    },
    async getCommissionBalances(group) {
      const rows = group === '1' ? [{ asset: 'USDT', amount: '12345678', scale: '6' }] : []
      return { ...list('risk.read', group, rows, false), as_of: '1/42', source: `ledger/group-${group}` }
    },
    async riskInsuranceLedger(group, page) {
      const legs: Row[] = group === '1' ? [{ account: '900', incarnation: '3', sequence: '12', index: '2', bucket: '1', asset: 'USDT', amount: '-12345', scale: '5', kind: '24', operation: '0102030405060708090a0b0c0d0e0f10' }] : []
      return list('risk.read', group, legs, true, page?.cursor, page?.limit)
    },
    async riskStuckReservations(group, page) {
      return list('risk.read', group, STUCK[group] ?? [], true, page?.cursor, page?.limit)
    },
    async getAccount(a) {
      return account('state.read', a, false)
    },
    async getAccountBalances(a) {
      return account('risk.read', a, true)
    },
    async listFundRequests(page) {
      return list('risk.read', undefined, FUND_REQUESTS, true, page?.cursor, page?.limit)
    },
    async listSystemAccounts() {
      return list('state.read', undefined, sysAccts, false)
    },
    noteSystemAccount(r) {
      if (sysAccts.some((x) => x['account'] === r.account_id)) return
      sysAccts.push({ account: r.account_id, account_group_id: r.account_group_id, kind: r.kind, purpose: r.purpose, risk_group: r.risk_group, label: r.label, status: 'open' })
    },
    async retryLiquidation(acct, body, o) {
      need('liquidation.retry')
      const digest = JSON.stringify([acct, body])
      const derived = derivedId(`${deps.who().operator}|retryLiquidation|${acct}|${o.idempotencyKey}`)
      const prior = seen.get(derived)
      if (prior) {
        if (prior.digest !== digest) throw err(409, 6002, 'this Idempotency-Key was used with a different request', { retry: 'RETRY_AFTER_OWN_ACTION' })
        if (prior.fail) throw prior.fail
        return { ...structuredClone(prior.resp as WriteResponse), replayed: true }
      }
      const row = (liqs.get(body.group) ?? []).find((l) => l.account === acct && l.instrument === body.instrument)
      const result = (outcome: GroupResult['outcome'], reason?: string): GroupResult => ({ group: body.group, intent_id: `${derived}-g${body.group}`, outcome, ...(reason !== undefined ? { reason } : {}), attempts: '1', elapsed_ms: '4' })
      if (!row) {
        const fail = err(502, 9006, 'the command was not confirmed by every group', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '1000', data: [result('failed', 'unknown_request')] })
        seen.set(derived, { digest, fail })
        throw fail
      }
      row.state = 'in_progress'
      row.last_error = ''
      row.attempts = String(BigInt(row.attempts) + 1n)
      const resp: WriteResponse = { replayed: false, derived_request_id: derived, ref: body.ref, audit_degraded: false, results: [result('applied')] }
      seen.set(derived, { digest, resp: structuredClone(resp) })
      return resp
    },
  }
}

function cursorIndex(c: string): number {
  let n = 0
  for (const ch of c.slice(1)) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}
function limitValue(s: string): number {
  let n = 0
  for (const ch of s) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}
