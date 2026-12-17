import { shallowRef, type ShallowRef } from 'vue'
import type { OperationId } from '../../api/generated/adminApi.ts'
import { IAM_OPERATION_IDS, type IamOperationId } from '../../api/iam.ts'
import type { ActionId, BuiltRequest } from './actions.ts'
import { ACTION_IDS } from './actions.ts'

// 未决请求持久化（docs/specs/admin-web.md §7.2）：结果未知（超时／断网／页面刷新）、待生效或部分生效的写请求，
// 记在 sessionStorage，刷新后在待办视图顶部提示「是否重放核对」。
// 只存请求本身（方法、路径、键、体、时间、操作员名、核对方式），**不存令牌**：写入前按白名单字段重新拼装，
// 读出时同样逐字段校验，别的字段一概丢弃。存储不可用时退化为只在本页内存里保存，不崩。

export const UNRESOLVED_KEY = 'admin-web.unresolved.v1'

export type CheckKind = 'replay' | 'readback'

// §7.2 的按路由分类表：走幂等库的写（带 Control 的意图管线、freeze）用同键同体重放核对；其余只能回读。
type AnyOp = OperationId | IamOperationId
// IAM 写自带幂等表（admin-iam.md §6），同键同体重放核对。
const REPLAY_OPS: readonly AnyOp[] = [
  ...IAM_OPERATION_IDS,
  'tradingHalt',
  'tradingResume',
  'tradingCloseOnly',
  'setSettlementPrice',
  'serviceOpen',
  'serviceClose',
  'setMark',
  'overrideMark',
  'setAccountStatus',
  'setAccountDisposition',
  'adjustAccount',
  'adjustInsuranceFund',
  'releaseRestrictedFunds',
  'freezeUser',
  // 系统账户：确定性幂等键，同键同体重试即收口（设计 adminapi-system-account-single.md §3）
  'openSystemAccount',
  // 子系统暂停／继续：同键重试，子系统按 request_id 去重（设计 adminapi-subsystem-control.md §3）
  'pauseSubsystem',
  'resumeSubsystem',
  // 手工平仓：风控按 request_id 去重，同键重试收口
  'closePosition',
  // 强平重试：幂等（只清标记），同键重试收口
  'retryLiquidation',
  // 用户等级固定／取消固定：账户服务按 request_id 去重，同键重试收口
  'pinAccountTier',
  'unpinAccountTier',
  // 合约目录登记／上币／下币：目录按 request_id 去重，同键重试收口
  'bootstrapInstruments',
  'registerInstrumentAsset',
  'registerInstrument',
  'listInstrument',
  'updateInstrument',
  'updateInstrumentRisk',
  'delistInstrument',
  'addMatcherInstrument',
  // 合约更新推送的人工动作：同键重放返回原结果（或原拒绝），不再执行
  'resendInstrumentEndpoint',
  'resyncInstrumentEndpoint',
  'clearInstrumentEndpointStaged',
  'resubmitInstrumentGroup',
  'deregisterInstrumentEndpoint',
  'adjudicateAuthorityRegression',
]
export function checkKindOf(op: AnyOp): CheckKind {
  return REPLAY_OPS.includes(op) ? 'replay' : 'readback'
}

export interface UnresolvedRecord {
  key: string
  specId: ActionId
  target: string
  operationId: AnyOp
  method: string
  path: string
  pathArgs: Record<string, string>
  body: Record<string, unknown>
  at: number
  operator: string
  check: CheckKind
  // 请求内容的摘要：重放前重算并比对，被改动过（如手改 sessionStorage）就拒绝重放。
  digest: string
}

// 键按字母序的规范 JSON，再取 FNV-1a 摘要（防误改，不是密码学防篡改）。
function canon(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(canon).join(',')}]`
  if (typeof v === 'object' && v !== null) {
    const o = v as Record<string, unknown>
    return `{${Object.keys(o).sort().map((k) => `${JSON.stringify(k)}:${canon(o[k])}`).join(',')}}`
  }
  return JSON.stringify(v) ?? 'null'
}
export function digestOf(r: Pick<UnresolvedRecord, 'key' | 'operationId' | 'method' | 'path' | 'pathArgs' | 'body'>): string {
  const text = canon([r.key, r.operationId, r.method, r.path, r.pathArgs, r.body])
  let h = 0x811c9dc5
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193) >>> 0
  return h.toString(16).padStart(8, '0')
}
export const recordIntact = (r: UnresolvedRecord): boolean => r.digest === digestOf(r)

// 操作员比对：空名字（whoami 缺失或空串）一律视为不一致，不允许重放。
export const sameOperator = (recordOp: string, me: string | undefined): boolean => recordOp !== '' && me !== undefined && me !== '' && recordOp === me

export function makeRecord(specId: ActionId, target: string, req: BuiltRequest, key: string, operator: string, at: number): UnresolvedRecord {
  const base = {
    key,
    operationId: req.operationId,
    method: req.method,
    path: req.path,
    pathArgs: { ...req.pathArgs },
    body: { ...req.body },
  }
  return {
    key,
    specId,
    target,
    operationId: req.operationId,
    method: req.method,
    path: req.path,
    pathArgs: { ...req.pathArgs },
    body: { ...req.body },
    at,
    operator,
    check: checkKindOf(req.operationId),
    digest: digestOf(base),
  }
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

// 逐字段校验并重新拼装：不认识的字段（含任何可能混进来的令牌）都不会再被写回。
function parseRecord(v: unknown): UnresolvedRecord | null {
  if (!isObj(v)) return null
  const { key, specId, target, operationId, method, path, pathArgs, body, at, operator, check, digest } = v
  if (typeof digest !== 'string') return null
  if (typeof key !== 'string' || typeof target !== 'string' || typeof operationId !== 'string' || typeof method !== 'string' || typeof path !== 'string') return null
  if (typeof specId !== 'string' || !(ACTION_IDS as readonly string[]).includes(specId)) return null
  if (typeof operator !== 'string' || typeof at !== 'number' || !Number.isFinite(at)) return null
  if (check !== 'replay' && check !== 'readback') return null
  if (!isObj(pathArgs) || !Object.values(pathArgs).every((x) => typeof x === 'string')) return null
  if (!isObj(body)) return null
  return {
    key,
    specId: specId as ActionId,
    target,
    operationId: operationId as AnyOp,
    method,
    path,
    pathArgs: { ...(pathArgs as Record<string, string>) },
    body: { ...body },
    at,
    operator,
    check,
    digest,
  }
}

function readStorage(): UnresolvedRecord[] {
  try {
    const raw = window.sessionStorage.getItem(UNRESOLVED_KEY)
    if (!raw) return []
    const arr: unknown = JSON.parse(raw)
    return Array.isArray(arr) ? arr.map(parseRecord).filter((r): r is UnresolvedRecord => r !== null) : []
  } catch {
    return []
  }
}

function writeStorage(list: readonly UnresolvedRecord[]): void {
  try {
    if (list.length === 0) window.sessionStorage.removeItem(UNRESOLVED_KEY)
    else window.sessionStorage.setItem(UNRESOLVED_KEY, JSON.stringify(list.map((r) => parseRecord(r)).filter((r) => r !== null)))
  } catch {
    // 存储不可用（隐私模式、配额）：退化为只在本页内存里保存。
  }
}

let loaded = false
const records: ShallowRef<UnresolvedRecord[]> = shallowRef([])

function ensure(): void {
  if (loaded) return
  loaded = true
  records.value = readStorage()
}

export interface UnresolvedStore {
  list: Readonly<ShallowRef<UnresolvedRecord[]>>
  add(r: UnresolvedRecord): void
  remove(key: string): void
  forTarget(target: string): UnresolvedRecord | undefined
}

export function useUnresolved(): UnresolvedStore {
  ensure()
  function commit(next: UnresolvedRecord[]): void {
    records.value = next
    writeStorage(next)
  }
  return {
    list: records,
    add: (r) => {
      ensure()
      commit([...records.value.filter((x) => x.key !== r.key), r])
    },
    remove: (key) => {
      ensure()
      if (records.value.some((x) => x.key === key)) commit(records.value.filter((x) => x.key !== key))
    },
    forTarget: (target) => {
      ensure()
      return records.value.find((x) => x.target === target)
    },
  }
}

// 测试用：丢掉内存里的副本，下次使用时重新从存储读。
export function resetUnresolved(): void {
  loaded = false
  records.value = []
}
