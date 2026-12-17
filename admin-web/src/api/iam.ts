import { BadResponseError } from './client.ts'
import { ADMIN_BASE, getJson, requestJson } from './http.ts'
import type { FeatureTier } from './generated/features.ts'

// 管理员／角色／审计查询的接口形状：已对齐真后端（docs/specs/adminapi-admin-lifecycle.md §2／§5，
// internal/adminapi/iam_*.go，services/admin/contracts/admin-openapi.json）。权限名是 iam.read／iam.write，功能项 iam 来自生成物。
// mock（api/mock/iam.ts）按同一形状实现；本文件不进 src/api/generated：那是从后端 Go 文件生成的，不许手改。

export const IAM_OPERATION_IDS = ['createAdmin', 'setAdminRoles', 'disableAdmin', 'enableAdmin', 'createRole', 'updateRole'] as const
export type IamOperationId = (typeof IAM_OPERATION_IDS)[number]

export const IAM_OPERATIONS: Readonly<Record<IamOperationId, { method: 'POST' | 'PUT'; path: string; permission: string }>> = {
  createAdmin: { method: 'POST', path: '/api/pri/v1/admin/iam/admins', permission: 'iam.write' },
  setAdminRoles: { method: 'PUT', path: '/api/pri/v1/admin/iam/admins/{name}', permission: 'iam.write' },
  disableAdmin: { method: 'POST', path: '/api/pri/v1/admin/iam/admins/{name}/disable', permission: 'iam.write' },
  enableAdmin: { method: 'POST', path: '/api/pri/v1/admin/iam/admins/{name}/enable', permission: 'iam.write' },
  createRole: { method: 'POST', path: '/api/pri/v1/admin/iam/roles', permission: 'iam.write' },
  updateRole: { method: 'PUT', path: '/api/pri/v1/admin/iam/roles/{role}', permission: 'iam.write' },
}
export function isIamOperation(op: string): op is IamOperationId {
  return (IAM_OPERATION_IDS as readonly string[]).includes(op)
}

// 6014「IAM 规则拒绝」的封闭 reason（后端 iam_routes.go；没有 role_in_use：角色停用功能已删除）。
export const IAM_RULE_REASONS = ['self_change', 'name_taken', 'exclusion_violation', 'last_super_admin', 'last_halt_holder', 'file_managed', 'sources_required', 'sources_invalid'] as const
export type IamRuleReason = (typeof IAM_RULE_REASONS)[number]
export const MAX_ALLOWED_SOURCES = 20
export const ERR_IAM_RULE = 6014

export interface AdminRow {
  name: string
  source: 'file' | 'iam'
  roles: string[]
  // CIDR 或单地址（后端规整：单地址成 /32、/128），至少一项、至多 20 项、不含 /0
  allowed_sources: string[]
  status: 'enabled' | 'disabled'
  created_at: string
  // 空串＝从未活动
  last_active_at: string
  note: string
}
export interface AdminsResponse {
  items: AdminRow[]
}

export interface RoleFeatureTier {
  id: string
  tier: FeatureTier
}
export interface RoleRow {
  name: string
  kind: 'builtin' | 'custom'
  status: 'active'
  features: RoleFeatureTier[]
  // 编译后的权限集合（只读展示；互斥判断用）
  permissions: string[]
  // 持有该角色的管理员数（十进制字符串）
  user_count: string
  created_at: string
}
export interface RolesResponse {
  items: RoleRow[]
}

// 互斥对：两侧权限不得出现在同一管理员（或同一角色）的并集里。
export interface ConflictPair {
  left: string[]
  right: string[]
}
export interface IamCatalog {
  conflict_pairs: ConflictPair[]
}

export interface IamWriteResponse {
  replayed: boolean
  ref: string
  audit_degraded: boolean
  // 高危变更：已在审计里标记并告警（admin-iam.md §4）
  high_risk: boolean
  // 创建管理员：服务端生成，只在这一次响应里出现；不存任何地方，丢了只能重置。
  password?: string
  password_issued?: boolean
  password_shown_before?: boolean
  // 是否签发过令牌（创建为 true）；token 被界面清掉后仍为 true，用来显示「不可再查看」。
  token_issued: boolean
  // 同键重放：令牌不再出现。
  token_shown_before: boolean
  admin?: AdminRow
  role?: RoleRow
}

export interface CreateAdminRequest {
  name: string
  roles: string[]
  allowed_sources: string[]
  note: string
  ref: string
  reason: string
}
// 至少给 roles 与 allowed_sources 之一；本页两项都给。
export interface SetAdminRolesRequest {
  reset_password?: boolean
  roles?: string[]
  allowed_sources?: string[]
  ref: string
  reason: string
}
export interface AdminSwitchRequest {
  ref: string
  reason: string
}
export interface RoleBody {
  name: string
  features: RoleFeatureTier[]
  ref: string
  reason: string
}

export const AUDIT_BUSINESSES = ['trade', 'price', 'account', 'funds', 'sysacct', 'pending', 'iam', 'instrument'] as const
export type AuditBusiness = (typeof AUDIT_BUSINESSES)[number]
export const AUDIT_RESULTS = ['applied', 'failed', 'unknown', 'sent_unconfirmed'] as const
export type AuditResult = (typeof AUDIT_RESULTS)[number]

export interface AuditQuery {
  // RFC 3339 UTC 毫秒字符串，左闭右开；不经 Number
  from?: string
  to?: string
  business?: string
  // 仅全部视图
  operator?: string
  cursor?: string
  limit?: string
}
export interface AuditItem {
  at: string
  operator: string
  business: string
  action: string
  target: string
  ref: string
  result: AuditResult
  request_id: string
  high_risk?: boolean
}
// 不给总数，只告知还有没有更多。
export interface AuditResponse {
  items: AuditItem[]
  next_cursor: string
  has_more: boolean
  audit_degraded: boolean
}

export interface IamWriteOpts {
  proof?: string
  idempotencyKey: string
  signal?: AbortSignal
}

export interface IamApi {
  catalog(signal?: AbortSignal): Promise<IamCatalog>
  admins(signal?: AbortSignal): Promise<AdminsResponse>
  roles(signal?: AbortSignal): Promise<RolesResponse>
  createAdmin(body: CreateAdminRequest, o: IamWriteOpts): Promise<IamWriteResponse>
  setAdminRoles(name: string, body: SetAdminRolesRequest, o: IamWriteOpts): Promise<IamWriteResponse>
  disableAdmin(name: string, body: AdminSwitchRequest, o: IamWriteOpts): Promise<IamWriteResponse>
  enableAdmin(name: string, body: AdminSwitchRequest, o: IamWriteOpts): Promise<IamWriteResponse>
  createRole(body: RoleBody, o: IamWriteOpts): Promise<IamWriteResponse>
  updateRole(name: string, body: RoleBody, o: IamWriteOpts): Promise<IamWriteResponse>
  // 任何管理员：只含本人（后端强制，不收 operator 参数）
  myHistory(q: AuditQuery, signal?: AbortSignal): Promise<AuditResponse>
  // 需要 audit.read：全部
  auditRecords(q: AuditQuery, signal?: AbortSignal): Promise<AuditResponse>
}

const AUDIT_PARAMS = ['from', 'to', 'business', 'operator', 'cursor', 'limit'] as const

// 后端的 result 是自由文本：意图状态（pending／applied／failed／superseded／cancelled，多组时逗号连接）、
// 错误词或「已发出未确认」；页面只认四个取值，这里归一，认不出的归 unknown（宁可显示未知也不显示成功）。
export function auditResultOf(raw: unknown): AuditResult {
  if (typeof raw !== 'string' || raw === '') return 'unknown'
  const parts = raw.split(',')
  if (parts.includes('failed') || parts.includes('cancelled')) return 'failed'
  if (parts.includes('pending') || raw === '已发出未确认') return 'sent_unconfirmed'
  if (parts.every((p) => p === 'applied' || p === 'superseded')) return 'applied'
  return 'unknown'
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : ''
}

function toAuditResponse(b: unknown): AuditResponse {
  const o = b as Record<string, unknown> | null
  if (typeof o !== 'object' || o === null || !Array.isArray(o['items']) || typeof o['has_more'] !== 'boolean' || typeof o['next_cursor'] !== 'string' || typeof o['audit_degraded'] !== 'boolean') {
    throw new BadResponseError(200, 'audit shape')
  }
  const items = (o['items'] as unknown[]).map((x): AuditItem => {
    const r = (typeof x === 'object' && x !== null ? x : {}) as Record<string, unknown>
    return {
      at: str(r['at']),
      operator: str(r['operator']), // 「我的操作记录」没有这一列
      business: str(r['business']),
      action: str(r['action']),
      target: str(r['target']),
      ref: str(r['ref']),
      result: auditResultOf(r['result']),
      request_id: str(r['derived_request_id']) || str(r['intent_id']),
      high_risk: r['high_risk'] === true,
    }
  })
  return { items, next_cursor: o['next_cursor'] as string, has_more: o['has_more'], audit_degraded: o['audit_degraded'] }
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}
function strList(v: unknown): v is string[] {
  return Array.isArray(v) && v.every((x) => typeof x === 'string')
}
function isAdminRow(v: unknown): v is AdminRow {
  return (
    isObj(v) && typeof v['name'] === 'string' && (v['source'] === 'file' || v['source'] === 'iam') && strList(v['roles']) && strList(v['allowed_sources']) &&
    (v['status'] === 'enabled' || v['status'] === 'disabled') && typeof v['created_at'] === 'string' && typeof v['last_active_at'] === 'string' && typeof v['note'] === 'string'
  )
}
function isRoleRow(v: unknown): v is RoleRow {
  return (
    isObj(v) && typeof v['name'] === 'string' && (v['kind'] === 'builtin' || v['kind'] === 'custom') && v['status'] === 'active' && Array.isArray(v['features']) &&
    strList(v['permissions']) && typeof v['user_count'] === 'string' && typeof v['created_at'] === 'string'
  )
}
const bad = (what: string): BadResponseError => new BadResponseError(200, `${what} shape`)

function toWriteResponse(b: unknown, key: 'admin' | 'role'): IamWriteResponse {
  if (!isObj(b) || typeof b['replayed'] !== 'boolean' || typeof b['ref'] !== 'string' || typeof b['audit_degraded'] !== 'boolean' || typeof b['high_risk'] !== 'boolean') throw bad('iam write')
  if (typeof b['token_issued'] !== 'boolean' || typeof b['token_shown_before'] !== 'boolean') throw bad('iam write')
  const row = b[key]
  if (key === 'admin' ? !isAdminRow(row) : !isRoleRow(row)) throw bad('iam write')
  const password = b['password']
  if (password !== undefined && typeof password !== 'string') throw bad('iam write')
  return {
    replayed: b['replayed'],
    ref: b['ref'],
    audit_degraded: b['audit_degraded'],
    high_risk: b['high_risk'],
    token_issued: b['token_issued'],
    password_issued: b['password_issued'] === true,
    password_shown_before: b['password_shown_before'] === true,
    token_shown_before: b['token_shown_before'],
    // 令牌只在创建响应里出现：这里只原样带出，由危险操作骨架清掉；不写任何存储、不进日志。
    ...(password !== undefined ? { password } : {}),
    ...(key === 'admin' ? { admin: row as AdminRow } : { role: row as RoleRow }),
  }
}

export function createHttpIamApi(getOperator: () => string | null = () => null): IamApi {
  const headers = (extra?: Record<string, string>): Record<string, string> => {
    const actor = extra?.['Idempotency-Key'] ? getOperator() : null
    return { Accept: 'application/json', ...extra, ...(actor ? { 'X-Admin-Operator': actor } : {}) }
  }
  const path = (id: IamOperationId, args: Record<string, string> = {}): string =>
    IAM_OPERATIONS[id].path.replace(/\{(\w+)\}/g, (_m, k: string) => encodeURIComponent(args[k] ?? ''))
  // 写请求绝不重试；Idempotency-Key 必填（同危险操作骨架）。
  const write = (id: IamOperationId, args: Record<string, string>, body: unknown, o: IamWriteOpts): Promise<unknown> => {
    if (o.idempotencyKey.length === 0) throw new RangeError('idempotencyKey is required')
    return requestJson(IAM_OPERATIONS[id].method, path(id, args), headers({ 'Idempotency-Key': o.idempotencyKey, ...(o.proof ? { 'X-Admin-TOTP': o.proof } : {}) }), body, o.signal)
  }
  const audit = async (p: string, q: AuditQuery, signal?: AbortSignal): Promise<AuditResponse> => {
    const qs = new URLSearchParams()
    for (const k of AUDIT_PARAMS) {
      const v = q[k]
      if (v !== undefined && v !== '') qs.set(k, v)
    }
    const query = qs.toString()
    return toAuditResponse(await getJson(`${ADMIN_BASE}${p}${query ? `?${query}` : ''}`, headers(), signal))
  }
  return {
    async catalog(signal) {
      const b = await getJson(`${ADMIN_BASE}/iam/catalog`, headers(), signal)
      if (!isObj(b) || !Array.isArray(b['conflict_pairs'])) throw bad('iam catalog')
      const pairs = b['conflict_pairs'].map((x): ConflictPair => {
        if (!isObj(x) || !strList(x['left']) || !strList(x['right'])) throw bad('iam catalog')
        return { left: x['left'], right: x['right'] }
      })
      return { conflict_pairs: pairs }
    },
    async admins(signal) {
      const b = await getJson(`${ADMIN_BASE}/iam/admins`, headers(), signal)
      if (!isObj(b) || !Array.isArray(b['items']) || !b['items'].every(isAdminRow)) throw bad('iam admins')
      return { items: b['items'] }
    },
    async roles(signal) {
      const b = await getJson(`${ADMIN_BASE}/iam/roles`, headers(), signal)
      if (!isObj(b) || !Array.isArray(b['items']) || !b['items'].every(isRoleRow)) throw bad('iam roles')
      return { items: b['items'] }
    },
    createAdmin: async (b, o) => toWriteResponse(await write('createAdmin', {}, b, o), 'admin'),
    setAdminRoles: async (name, b, o) => toWriteResponse(await write('setAdminRoles', { name }, b, o), 'admin'),
    disableAdmin: async (name, b, o) => toWriteResponse(await write('disableAdmin', { name }, b, o), 'admin'),
    enableAdmin: async (name, b, o) => toWriteResponse(await write('enableAdmin', { name }, b, o), 'admin'),
    createRole: async (b, o) => toWriteResponse(await write('createRole', {}, b, o), 'role'),
    updateRole: async (name, b, o) => toWriteResponse(await write('updateRole', { role: name }, b, o), 'role'),
    myHistory: (q, signal) => audit('/me/history', q, signal),
    auditRecords: (q, signal) => audit('/audit/records', q, signal),
  }
}

let current: IamApi | null = null
export function setIamApi(api: IamApi): void {
  current = api
}
export function useIamApi(): IamApi {
  if (!current) throw new Error('iam api not initialised: call setIamApi first')
  return current
}
