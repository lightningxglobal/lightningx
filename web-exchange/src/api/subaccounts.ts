// 交易账户（docs/specs/trading-accounts.md）：列出、创建、切换（带账户编号刷新令牌）。交易账户之间不允许转账（只能与资金账户互转），没有账户间划转。
// 接口字段是草案（设计文档 4.2）：这里的字段名按「备注名 label、account_id、is_main、created_at」写，落地时以接口合同为准。
// 所选账户编号记在本标签页的会话存储里（存取见 api/session.ts；它不是凭据，设计 5.2），页面刷新时带着它去刷新令牌。
import { rust, grant, read } from './rust/http'
import { bearer } from './session'
import { V1 } from '../apiPaths'
import { request } from './accountRequest'
import { granted, type Granted } from './client'

export const MAX_TRADING_ACCOUNTS = 20

export interface SubAccount {
  /** 账户编号（十进制字符串，不经过 number）。 */
  id: string
  /** 备注名；没有就是 null。 */
  label: string | null
  isMain: boolean
  /** 纪元纳秒；服务端没给就是 null。 */
  createdAtNs: bigint | null
}

export function subAccountFromWire(v: unknown): SubAccount {
  if (typeof v !== 'object' || v === null) throw new Error('交易账户不是对象')
  const o = v as Record<string, unknown>
  const id = o['account_id']
  if (typeof id !== 'string' || !/^\d+$/.test(id)) throw new Error('交易账户缺 account_id')
  const label = o['label'] ?? o['name']
  const ms = typeof o['created_at'] === 'string' ? Date.parse(o['created_at']) : Number.NaN
  return { id, label: typeof label === 'string' && label !== '' ? label : null, isMain: o['is_main'] === true, createdAtNs: Number.isNaN(ms) ? null : BigInt(ms) * 1_000_000n }
}

export async function listSubaccounts(token: string): Promise<SubAccount[]> {
  const r = rust ? await read('subaccounts',token) : await request('GET', `${V1}/subaccounts`, { token })
  const items = Array.isArray(r) ? r : typeof r === 'object' && r !== null ? (r as Record<string, unknown>)['accounts'] : undefined
  if (!Array.isArray(items)) throw new Error('响应缺少 accounts')
  return (items as unknown[]).map(subAccountFromWire)
}

/** 创建：幂等键由调用方给（同一次提交的重试复用同一个键）；备注名为空就不发这个字段。 */
export async function createSubaccount(token: string, label: string, idempotencyKey: string): Promise<SubAccount> {
  const body: Record<string, string> = label === '' ? {} : { label }
  if (rust) return subAccountFromWire(await read('subaccounts',token,body,undefined,'POST',idempotencyKey))
  return subAccountFromWire(await request('POST', `${V1}/subaccounts`, { token, body, idempotencyKey }))
}

/** 切换 = 带目标账户编号刷新令牌：只凭刷新 cookie，不带旧令牌。返回所选账户的新访问令牌。 */
export async function switchAccount(accountId: string): Promise<Granted> {
  if (rust) return grant(await read('auth/refresh',bearer(),{account_id:accountId}))
  return granted(await request('POST', `${V1}/auth/refresh`, { body: { account_id: accountId }, noRefresh: true }))
}

// 本标签页所选的账户编号：存取在会话模块里（api/session.ts）；刷新时带不带它由 client.ts 的 registerAccountSwitch 决定。
export { getSelectedAccount, setSelectedAccount } from './session'
