import {rust} from './rust/http'
import {checkTransfer} from './rust/transfers'
// 额度与划转状态的读口（契约：openapi 的 getOrderQuota、getTransferQuota、getTransferStatus）。
// 金额是十进制字符串，解成 Dec（缩放整数＋线上位数），不经过 number；笔数、毫秒是 JSON 整数，只当整数比较。
// 读不到（任何失败）由调用方显示「读取失败」，绝不当成 0 或「没有限制」；网关不自动重发这几个读，页面也不自动重发。
import { V1 } from '../apiPaths'
import { decFromWire, type Dec } from './accountRead'
import { request } from './client'
import { rfc3339ToNs } from './history'
import { parseFixed } from '../shared/format/fixed'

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

function count(o: Obj, key: string, path: string): number {
  const v = o[key]
  if (typeof v !== 'number' || !Number.isSafeInteger(v) || v < 0) throw new Error(`${path}.${key} 应为非负整数`)
  return v
}

function optDec(o: Obj, key: string, path: string): Dec | null {
  return Object.hasOwn(o, key) ? decFromWire(str(o, key, path), `${path}.${key}`) : null
}

// ---- 下单额度 ----

export interface OrderQuotaWindow {
  windowMs: number
  limit: number
  used: number
  remaining: number
  /** 到当前窗口结束还有多少毫秒（滑动窗口：到点后额度是逐步恢复的，不是一下回满）。 */
  resetMs: number
}

export interface OrderQuota {
  tier: number
  /** 依次是 10 秒与 60 秒窗口；网关没有账户等级表（下单不按等级限流）时为空。 */
  windows: OrderQuotaWindow[]
}

export function orderQuotaFromWire(raw: unknown, path = 'orderQuota'): OrderQuota {
  const o = obj(raw, path)
  const ws = o['windows']
  if (!Array.isArray(ws)) throw new Error(`${path}.windows 应为数组（没有等级表时是空数组）`)
  return {
    tier: count(o, 'tier', path),
    windows: ws.map((w, i) => {
      const p = `${path}.windows[${i}]`
      const x = obj(w, p)
      return { windowMs: count(x, 'window_ms', p), limit: count(x, 'limit', p), used: count(x, 'used', p), remaining: count(x, 'remaining', p), resetMs: count(x, 'reset_ms', p) }
    }),
  }
}

export async function getOrderQuota(token: string): Promise<OrderQuota> {
  return orderQuotaFromWire(await request('GET', `${V1}/order-quota`, { token }))
}

// ---- 每日划入额度 ----

export const TRANSFER_QUOTA_STATUSES = ['capped', 'not_configured', 'uncapped'] as const
export type TransferQuotaStatus = (typeof TRANSFER_QUOTA_STATUSES)[number]

export interface TransferQuota {
  asset: string
  status: TransferQuotaStatus
  /** capped 时有；其余是 null。 */
  limit: Dec | null
  used: Dec | null
  /** capped 与 not_configured（恒为 0）时有；uncapped 是 null。只是每日上限这一项的余量，不保证划入会被受理。 */
  remaining: Dec | null
  /** 用量下次归零的时刻（纪元纳秒）：下一个 UTC 零点。 */
  resetAtNs: bigint
  asOfSeq: bigint
}

export function transferQuotaFromWire(raw: unknown, path = 'transferQuota'): TransferQuota {
  const o = obj(raw, path)
  const status = TRANSFER_QUOTA_STATUSES.find((s) => s === str(o, 'status', path))
  if (status === undefined) throw new Error(`${path}.status 不是已知取值`)
  const limit = optDec(o, 'limit', path)
  const used = optDec(o, 'used', path)
  const remaining = optDec(o, 'remaining', path)
  // 契约写明的省略语义：capped 三者都有；not_configured 只有 remaining；uncapped 一个都没有。对不上就是应答不可信
  if (status === 'capped' && (limit === null || used === null || remaining === null)) throw new Error(`${path}: capped 缺 limit／used／remaining`)
  if (status === 'not_configured' && (limit !== null || used !== null || remaining === null)) throw new Error(`${path}: not_configured 只应有 remaining`)
  if (status === 'uncapped' && (limit !== null || used !== null || remaining !== null)) throw new Error(`${path}: uncapped 不应有金额`)
  return { asset: str(o, 'asset', path), status, limit, used, remaining, resetAtNs: rfc3339ToNs(str(o, 'reset_at', path)), asOfSeq: parseFixed(str(o, 'as_of_seq', path)) }
}

export async function getTransferQuota(token: string, asset: string): Promise<TransferQuota> {
  return transferQuotaFromWire(await request('GET', `${V1}/transfer-quota?asset=${encodeURIComponent(asset)}`, { token }))
}

// ---- 一笔划入的结果 ----

export const TRANSFER_STATUSES = ['pending', 'completed', 'not_executed', 'withdrawn', 'closed'] as const
export type TransferStatusName = (typeof TRANSFER_STATUSES)[number]

export interface TransferStatus {
  status: TransferStatusName
  requestId: string
  /** 这笔请求的有效期限（纪元纳秒）；没有是 null。 */
  validUntilNs: bigint | null
  /** 仅 pending：建议的读取间隔（毫秒）。 */
  pollAfterMs: number | null
  /** 仅 not_executed：错误码表里的码。 */
  errCode: number | null
}

export function transferStatusFromWire(raw: unknown, path = 'transferStatus'): TransferStatus {
  const o = obj(raw, path)
  const status = TRANSFER_STATUSES.find((s) => s === str(o, 'status', path))
  if (status === undefined) throw new Error(`${path}.status 不是已知取值`)
  str(o, 'status_url', path) // 必填
  const errCode = Object.hasOwn(o, 'err_code') ? count(o, 'err_code', path) : null
  return {
    status,
    requestId: str(o, 'request_id', path),
    validUntilNs: Object.hasOwn(o, 'valid_until') ? rfc3339ToNs(str(o, 'valid_until', path)) : null,
    pollAfterMs: Object.hasOwn(o, 'poll_after_ms') ? count(o, 'poll_after_ms', path) : null,
    errCode,
  }
}

/** 按划入时用的幂等键读结果。只读；处理中（pending）不是失败，按 pollAfterMs 间隔再读。 */
export async function getTransferStatus(token: string, requestId: string): Promise<TransferStatus> {
  if(rust) return checkTransfer(token,requestId)
  return transferStatusFromWire(await request('GET', `${V1}/transfer/status?request_id=${encodeURIComponent(requestId)}`, { token }))
}
