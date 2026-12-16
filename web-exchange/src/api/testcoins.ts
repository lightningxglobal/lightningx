// 测试币申请（契约：openapi 的 requestTestCoins／listTestCoins，需要 test-coins 能力）。
// 数量是十进制字符串，解成 Dec（缩放整数＋线上位数），不经过 number；幂等键由调用方给（令牌会话必须带）。
// 429（3014）的「多久之后能再申请」取信封的 retry_after_ms：合同写明它与 data 里的 next_allowed_at 是同一段等待，
// 而且是相对时长，不受本机时钟快慢影响。
import { V1 } from '../apiPaths'
import { decFromWire, type Dec } from './accountRead'
import { ApiError, request } from './client'
import { read, rust, RustError } from './rust/http'

async function coins(token: string, key?: string): Promise<unknown> {
  try {
    return await read('test-coins', token, key ? {} : undefined, undefined, 'POST', key)
  } catch (error) {
    if (!(error instanceof RustError) || ![404,429].includes(error.status)) throw error
    const limited = error.status === 429
    throw new ApiError(error.status, {
      errCode: limited ? 3014 : 1017, errMsg: error.message, retry: limited ? 'RETRY_AFTER_WAIT' : 'RETRY_NEVER',
      retryAfterMs: BigInt(error.retryAfterMs), requestId: '',
    }, error.message)
  }
}
import { rfc3339ToNs } from './history'

export const TEST_COIN_STATUSES = ['pending', 'applied', 'failed'] as const
export type TestCoinStatus = (typeof TEST_COIN_STATUSES)[number]

export const REJECT_REASONS = ['account_not_in_group', 'invalid_request', 'deposit_frozen', 'not_executed'] as const
export type RejectReason = (typeof REJECT_REASONS)[number]

export interface TestCoin {
  requestId: string
  status: TestCoinStatus
  asset: string
  amount: Dec
  /** 申请记下的时间（纪元纳秒）。 */
  createdAtNs: bigint
  /** 只在 failed 时有；合同之外的新原因归为 not_executed（界面给通用说法）。 */
  rejectReason: RejectReason | null
}

type Obj = Record<string, unknown>

function obj(v: unknown, path: string): Obj {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new Error(`${path} 应为对象`)
  return v as Obj
}

function str(o: Obj, key: string, path: string): string {
  const v = o[key]
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串`)
  return v
}

export function testCoinFromWire(raw: unknown, path = 'testCoin'): TestCoin {
  const o = obj(raw, path)
  const status = TEST_COIN_STATUSES.find((s) => s === str(o, 'status', path))
  if (status === undefined) throw new Error(`${path}.status 不是已知状态`)
  const reason = Object.hasOwn(o, 'reject_reason') ? str(o, 'reject_reason', path) : null
  return {
    requestId: str(o, 'request_id', path),
    status,
    asset: str(o, 'asset', path),
    amount: decFromWire(str(o, 'amount', path), `${path}.amount`),
    createdAtNs: rfc3339ToNs(str(o, 'created_at', path)),
    rejectReason: reason === null ? null : (REJECT_REASONS.find((r) => r === reason) ?? 'not_executed'),
  }
}

/** 申请测试币。同一个键重发返回已存在的那条（不再占用申请次数）；请求体是空对象。 */
export async function requestTestCoins(token: string, idempotencyKey: string): Promise<TestCoin> {
  return testCoinFromWire(rust ? await coins(token, idempotencyKey) : await request('POST', `${V1}/test-coins`, { token, body: {}, idempotencyKey }))
}

/** 本账户的申请记录，最新在前，最多 100 条，没有分页。 */
export async function listTestCoins(token: string): Promise<TestCoin[]> {
  const o = obj(rust ? await coins(token) : await request('GET', `${V1}/test-coins`, { token }), 'testCoins')
  if (!Array.isArray(o['requests'])) throw new Error('testCoins.requests 应为数组')
  return o['requests'].map((r, i) => testCoinFromWire(r, `testCoins.requests[${i}]`))
}
