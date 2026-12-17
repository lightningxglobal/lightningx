import { ApiError, ERR_FORBIDDEN, UnreachableError, type AdminApi } from '../client.ts'
import type { AccountTierResponse, TierWriteResponse } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 用户等级读口与 pin／unpin 的有状态 mock（对应后端 internal/adminapi/tier.go 的行为；仅 mock 构建引用）。
// pin 之后读到固定、unpin 之后恢复规则算出的等级；同一个幂等键重放返回已存结果（replayed:true）；同键异体 6002。
// 等级值一律是十进制整数字符串，不经 Number。
// 种子：账户 9001 已被固定（等级 7，规则算出 3）；账户 9002 自动（等级 3）；
//   账户 9004 的 pin／unpin 被账户服务拒绝（409/6006，reason=rejected）；账户 9005 第一次写「结果未知」（9001 tier_unknown，其实已处理），同键重试收口；其余账户不存在（422/1001）。
// 场景：?scenario=tier-not-supported｜tier-unavailable｜tier-unauthorized｜tier-unknown｜tier-not-configured

export const TIER_SCENARIOS = ['tier-not-supported', 'tier-unavailable', 'tier-unauthorized', 'tier-unknown', 'tier-not-configured'] as const
export type TierScenario = (typeof TIER_SCENARIOS)[number]

interface Acct {
  computed: string
  pin: { tier: string; operator: string; reason: string; at: string } | null
}

export interface TierMockDeps {
  scenario: string
  who: () => { operator: string; permissions: ReadonlySet<string> }
}

type Methods = Pick<AdminApi, 'getAccountTier' | 'pinAccountTier' | 'unpinAccountTier'>

interface Stored {
  digest: string
  resp: TierWriteResponse | null
  error: ApiError | null
}

export function createTierMock(deps: TierMockDeps): Methods {
  const accts = new Map<string, Acct>([
    ['9001', { computed: '3', pin: { tier: '7', operator: 'tara', reason: 'market maker agreement', at: '1795000000000' } }],
    ['9002', { computed: '3', pin: null }],
    ['9004', { computed: '2', pin: null }],
    ['9005', { computed: '1', pin: null }],
  ])
  const seen = new Map<string, Stored>()
  const hung = new Set<string>()
  const need = (p: string): void => {
    if (!deps.who().permissions.has(p)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
  }
  const missing = () => err(422, 1001, 'account_not_found: accountd has no such account', { data: [{ name: 'reason', value: 'account_not_found' }] })
  const named = (): Pick<AccountTierResponse, 'status' | 'unavailable'> | null => {
    switch (deps.scenario) {
      case 'tier-not-supported':
        return { status: 'not_supported' }
      case 'tier-unauthorized':
        return { status: 'unauthorized' }
      case 'tier-unknown':
        return { status: 'unknown' }
      case 'tier-not-configured':
        return { status: 'not_configured' }
      case 'tier-unavailable':
        return { status: 'unavailable', unavailable: 'warming_up' }
      default:
        return null
    }
  }
  const current = (a: Acct): string => a.pin?.tier ?? a.computed

  async function write(op: 'pin' | 'unpin', account: string, body: { ref: string; reason: string; tier?: string }, o: { idempotencyKey: string }): Promise<TierWriteResponse> {
    need('tier.pin')
    if (deps.scenario === 'write-down') throw new UnreachableError()
    const digest = JSON.stringify([op, account, body])
    const derived = derivedId(`${deps.who().operator}|${op}AccountTier|${account}|${o.idempotencyKey}`)
    const prior = seen.get(derived)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'this Idempotency-Key was used with a different request', { retry: 'RETRY_AFTER_OWN_ACTION' })
      if (prior.error) throw prior.error
      return { ...(prior.resp as TierWriteResponse), replayed: true }
    }
    const done = (resp: TierWriteResponse): TierWriteResponse => {
      seen.set(derived, { digest, resp, error: null })
      return resp
    }
    if (deps.scenario === 'tier-not-supported') {
      return done({ replayed: false, derived_request_id: derived, ref: body.ref, applied: false, result: 'not_supported', message: '账户服务暂不支持等级 pin／unpin' })
    }
    const a = accts.get(account)
    if (!a) throw missing()
    if (account === '9004') {
      const e = err(409, 6006, 'accountd refused the tier write: rejected', { data: [{ name: 'reason', value: 'rejected' }] })
      seen.set(derived, { digest, resp: null, error: e })
      throw e
    }
    if (op === 'pin') a.pin = { tier: body.tier ?? '', operator: deps.who().operator, reason: body.reason, at: String(Date.now()) }
    else a.pin = null
    const resp = done({ replayed: false, derived_request_id: derived, ref: body.ref, applied: true, result: 'applied', tier: current(a), pinned: a.pin !== null })
    // 结果未知：其实已处理，第一次回 9001；同键重放收口（返回已存结果）。
    if (account === '9005' && !hung.has(account)) {
      hung.add(account)
      throw err(503, 9001, 'accountd gave no usable answer and the write may have been applied; repeat with the same Idempotency-Key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'tier_unknown' })
    }
    return resp
  }

  return {
    async getAccountTier(account): Promise<AccountTierResponse> {
      need('risk.read')
      const n = named()
      if (n) return { account, ...n, ...(n.status === 'unavailable' ? { as_of: '8812001', source: 'accountd-dev' } : {}) }
      const a = accts.get(account)
      if (!a) throw missing()
      return {
        account,
        status: 'ok',
        as_of: '8812001',
        source: 'accountd-dev',
        tier: current(a),
        pinned: a.pin !== null,
        pin: a.pin === null ? null : { operator: a.pin.operator, reason: a.pin.reason, at: a.pin.at },
        computed_tier: a.computed,
        rules_version: 'r12',
      }
    },
    pinAccountTier: (account, body, o) => write('pin', account, body, o),
    unpinAccountTier: (account, body, o) => write('unpin', account, body, o),
  }
}
