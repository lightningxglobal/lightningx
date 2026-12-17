import { ApiError, ERR_FORBIDDEN, UnreachableError, type AdminApi } from '../client.ts'
import type { AccountPositionRow, AccountPositionsResponse, PositionCloseResponse } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 持仓读口与手工平仓的有状态 mock（对应后端 internal/adminapi/positions.go 的行为；仅 mock 构建引用）。
// 平仓 = 向市场发一张只减仓 IOC（尽力一次，真实成交价）；部分成交是 200，带 filled_qty／remaining_qty／avg_price。
// 平仓会减少持仓；同一个幂等键重放返回已存结果（replayed:true）；同键异体 6002。数值用 BigInt 做定点运算，不经 Number。
// 种子（与 cmd/adminapid-dev 同一套思路）：
//   组 1 账户 9002：四个合约，其中合约 6 标记价过期（no_band_reference）、合约 10 已摘牌且无标记价；
//   组 1 账户 9003：账户在标记价下权益已为负，任何平仓被拒（account_insolvent）；
//   组 2 账户 9004：合约 6 订单簿只有 40.000 可成交（部分成交，剩余 60.000 留着，可再次提交）；合约 8 完全没有对手盘（零成交）；
//   组 1 账户 9005：平仓第一次「结果未知」（9001 force_close_unknown，其实已结算），同键重试收口。
// 场景：?scenario=positions-not-supported｜positions-unavailable｜positions-unknown｜positions-unauthorized｜close-not-supported

export const POSITION_SCENARIOS = ['positions-not-supported', 'positions-unavailable', 'positions-unknown', 'positions-unauthorized', 'close-not-supported'] as const
export type PositionScenario = (typeof POSITION_SCENARIOS)[number]

interface Seed {
  instrument: string
  qty: string
  cost: string
  mark: string
  markAgeMs: string
  upl: string
  mm: string
  liquidating?: boolean
  partialAt?: string
  noFill?: boolean
  insolvent?: boolean
}

const SEEDS: Record<string, Seed[]> = {
  '1:9002': [
    { instrument: '1', qty: '2.000000', cost: '128000.000000', mark: '65123.45', markAgeMs: '1200', upl: '2.490000', mm: '650.000000' },
    { instrument: '3', qty: '10.00000', cost: '33900.000000', mark: '3472.75', markAgeMs: '800', upl: '825.000000', mm: '340.000000' },
    { instrument: '6', qty: '150.000', cost: '22000.000000', mark: '147.800', markAgeMs: '600000', upl: '0.000000', mm: '220.000000', liquidating: true },
    { instrument: '10', qty: '5.00', cost: '1000.000000', mark: '0.000', markAgeMs: '0', upl: '0.000000', mm: '10.000000' },
  ],
  '1:9003': [
    { instrument: '1', qty: '0.500000', cost: '32000.000000', mark: '65123.45', markAgeMs: '1200', upl: '-150.000000', mm: '160.000000', insolvent: true },
    { instrument: '3', qty: '4.00000', cost: '14000.000000', mark: '3472.75', markAgeMs: '800', upl: '-2000000.000000', mm: '140.000000', insolvent: true },
  ],
  '2:9004': [
    { instrument: '6', qty: '100.000', cost: '14700.000000', mark: '147.800', markAgeMs: '900', upl: '-3000.000000', mm: '150.000000', partialAt: '40.000' },
    { instrument: '8', qty: '100.000', cost: '12.000000', mark: '12.000', markAgeMs: '900', upl: '-0.500000', mm: '1.200000', noFill: true },
  ],
  '1:9005': [{ instrument: '1', qty: '1.000000', cost: '64000.000000', mark: '65123.45', markAgeMs: '1000', upl: '1123.450000', mm: '320.000000' }],
}
const STALE_AFTER_MS = 60000n

function frac(s: string): number {
  const i = s.indexOf('.')
  return i < 0 ? 0 : s.length - i - 1
}
// 十进制字符串 ↔ 按 scale 放大的 BigInt（只给 mock 用）。
function raw(s: string, scale: number): bigint {
  const neg = s.startsWith('-')
  const t = neg ? s.slice(1) : s
  const [i = '0', f = ''] = t.split('.')
  const v = BigInt(i + f.padEnd(scale, '0'))
  return neg ? -v : v
}
function fmt(v: bigint, scale: number): string {
  const neg = v < 0n
  let s = (neg ? -v : v).toString().padStart(scale + 1, '0')
  if (scale > 0) s = `${s.slice(0, s.length - scale)}.${s.slice(s.length - scale)}`
  return neg ? `-${s}` : s
}

interface Stored {
  digest: string
  resp: PositionCloseResponse | null
  error: ReturnType<typeof err> | null
}

export interface PositionMockDeps {
  scenario: string
  who: () => { operator: string; permissions: ReadonlySet<string> }
}

type Methods = Pick<AdminApi, 'getPositions' | 'closePosition'>

export function createPositionMock(deps: PositionMockDeps): Methods {
  const book = new Map<string, Seed[]>(Object.entries(SEEDS).map(([k, v]) => [k, v.map((r) => ({ ...r }))]))
  const seen = new Map<string, Stored>()
  const hung = new Set<string>()

  const toRow = (s: Seed): AccountPositionRow => ({
    instrument: s.instrument,
    qty: s.qty,
    cost_basis: s.cost,
    mark_price: s.mark,
    mark_age_ms: s.markAgeMs,
    unrealized_pnl: s.upl,
    maintenance_margin: s.mm,
    liquidating: s.liquidating === true,
  })
  const need = (p: string) => {
    if (!deps.who().permissions.has(p)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
  }
  const refuse = (reason: string) =>
    reason === 'account_not_found'
      ? err(422, 1001, 'the risk side has no such account in this group: account_not_found', { data: [{ name: 'reason', value: reason }] })
      : err(409, 6006, `the risk side refused the close, nothing was sent to the market: ${reason}`, { data: [{ name: 'reason', value: reason }] })

  // 结算一次：返回响应或抛信封。会改持仓。
  function settle(account: string, group: string, instrument: string, qtyText: string, ref: string, derived: string): PositionCloseResponse {
    const rows = book.get(`${group}:${account}`)
    if (!rows) throw refuse('account_not_found')
    const row = rows.find((r) => r.instrument === instrument)
    if (!row) throw refuse('no_position')
    if (instrument === '10') throw refuse('instrument_delisted')
    const qs = frac(row.qty)
    if (qtyText !== 'all' && frac(qtyText) > qs) throw err(422, 1001, `qty must be "all" or a positive decimal with at most ${qs} fraction digits`)
    const held = raw(row.qty, qs)
    const want = qtyText === 'all' ? held : raw(qtyText, qs)
    if (want > held) throw refuse('qty_exceeds')
    if (row.insolvent === true) throw refuse('account_insolvent')
    if (BigInt(row.markAgeMs) > STALE_AFTER_MS || raw(row.mark, frac(row.mark)) === 0n) throw refuse('no_band_reference')
    let take = row.noFill === true ? 0n : want
    if (row.partialAt !== undefined && take > raw(row.partialAt, qs)) take = raw(row.partialAt, qs)
    if (take === 0n) {
      return { replayed: false, derived_request_id: derived, ref, applied: true, result: 'applied', outcome: { filled_qty: fmt(0n, qs), remaining_qty: fmt(want, qs), avg_price: '', realized_pnl: fmt(0n, 6) } }
    }
    const pnl = (raw(row.upl, 6) * take) / held
    // 成交价按订单簿：比标记价差 5 个基点（多头卖得更低）。
    const ms = frac(row.mark)
    const avg = (raw(row.mark, ms) * 9995n) / 10000n
    row.qty = fmt(held - take, qs)
    row.upl = fmt(raw(row.upl, 6) - pnl, 6)
    if (held - take === 0n) rows.splice(rows.indexOf(row), 1)
    const outcome = { filled_qty: fmt(take, qs), remaining_qty: fmt(want - take, qs), avg_price: fmt(avg, ms), realized_pnl: fmt(pnl, 6) }
    return { replayed: false, derived_request_id: derived, ref, applied: true, result: 'applied', outcome }
  }

  return {
    async getPositions(account, group): Promise<AccountPositionsResponse> {
      need('risk.read')
      const sc = deps.scenario
      const base = { group, account }
      if (sc === 'positions-not-supported') return { ...base, status: 'not_supported' }
      if (sc === 'positions-unauthorized') return { ...base, status: 'unauthorized' }
      if (sc === 'positions-unknown') return { ...base, status: 'unknown' }
      if (sc === 'positions-unavailable') return { ...base, status: 'unavailable', unavailable: 'warming_up', as_of: '8812001', source: 'riskd-1' }
      return { ...base, status: 'ok', as_of: '8812001', source: 'riskd-1', positions: (book.get(`${group}:${account}`) ?? []).map(toRow) }
    },
    async closePosition(account, body, o): Promise<PositionCloseResponse> {
      need('position.close')
      if (deps.scenario === 'write-down') throw new UnreachableError()
      const digest = JSON.stringify([account, body])
      const derived = derivedId(`${deps.who().operator}|closePosition|${account}|${o.idempotencyKey}`)
      const prior = seen.get(derived)
      if (prior) {
        if (prior.digest !== digest) throw err(409, 6002, 'this Idempotency-Key was used with a different request', { retry: 'RETRY_AFTER_OWN_ACTION' })
        if (prior.error) throw prior.error
        return { ...(prior.resp as PositionCloseResponse), replayed: true }
      }
      if (deps.scenario === 'close-not-supported') {
        const resp: PositionCloseResponse = { replayed: false, derived_request_id: derived, ref: body.ref, applied: false, result: 'not_supported', message: '风控暂不支持手工平仓' }
        seen.set(derived, { digest, resp, error: null })
        return resp
      }
      const hangKey = `${body.group}:${account}`
      try {
        const resp = settle(account, body.group, body.instrument, body.qty, body.ref, derived)
        seen.set(derived, { digest, resp, error: null })
        // 结果未知：其实已结算，第一次回 9001；同键重放收口（返回已存结果）。
        if (account === '9005' && !hung.has(hangKey)) {
          hung.add(hangKey)
          throw err(503, 9001, 'the risk side gave no usable answer and the position may have been settled; repeat with the same Idempotency-Key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'force_close_unknown' })
        }
        return resp
      } catch (e) {
        if (e instanceof ApiError && e.errCode !== 9001) seen.set(derived, { digest, resp: null, error: e })
        throw e
      }
    },
  }
}
