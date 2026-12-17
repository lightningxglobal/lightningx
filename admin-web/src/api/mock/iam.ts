import { ApiError, BadResponseError, UnreachableError, ERR_AUTH_FAILED, ERR_FORBIDDEN } from '../client.ts'
import { FEATURE_IDS, ROLE_FEATURES, type FeatureId, type FeatureTier } from '../generated/features.ts'
import { ROLES } from '../generated/perms.ts'
import {
  AUDIT_BUSINESSES,
  ERR_IAM_RULE,
  IAM_OPERATIONS,
  type AdminRow,
  type AdminSwitchRequest,
  type AdminsResponse,
  type AuditItem,
  type AuditQuery,
  type AuditResponse,
  type ConflictPair,
  type CreateAdminRequest,
  type IamApi,
  type IamCatalog,
  type IamOperationId,
  type IamWriteOpts,
  type IamWriteResponse,
  type RoleBody,
  type RoleRow,
  type RolesResponse,
  type SetAdminRolesRequest,
} from '../iam.ts'
import { BUSINESS_WRITE_PERMISSIONS, GRANTABLE_ROW_IDS, IAM_NAME_RE, allowedTiers, conflictsOf, isHighRisk, permissionsOf, sourcesContain, sourcesProblem } from '../iamRules.ts'
import { isRole, isScenario, whoamiFor } from './fixtures.ts'
import { WRITE_TIMEOUT_MS, err, hex } from './writes.ts'

// 管理员、角色、审计查询的 mock：形状与规则对齐真后端（internal/adminapi/iam_*.go：字段、6014 reason、allowed_sources、
// 权限 iam.read／iam.write），保证无后端开发时页面行为与真后端一致。仅 mock 构建引用（见 eslint 的 no-restricted-imports）。
// 令牌约定：mock:super-admin（超管，generated 里的 super-admin 角色）。mock 把「当前请求来源」当作 127.0.0.1。
// 有状态：创建后列表里出现、令牌只在成功回执里一次（不存任何地方）、停用后状态变化；每个成功的写追加一条审计。
// 场景（?scenario=）：audit_degraded（审计页降级提示）、empty（审计无记录）、down、slow、write-*（IAM 写的失败场景）。

export const SLOW_MS = 1500
const SEED_NOW = '2026-11-22T08:00:00.000Z'

export const CONFLICT_PAIRS: ConflictPair[] = [
  { left: ['trading.halt', 'trading.close_only', 'service.close'], right: ['trading.resume', 'service.open'] },
  { left: ['ledger.adjust', 'insurance.fund'], right: ['mark.override'] },
  { left: ['system.account.open'], right: ['ledger.adjust', 'insurance.fund'] },
  // 管理权限与全部业务写权限互斥（后端 conflictPairs）：超管不能给自己加业务角色
  { left: ['iam.write'], right: [...BUSINESS_WRITE_PERMISSIONS] },
]

function seedAdmins(): AdminRow[] {
  const a = (name: string, source: 'file' | 'iam', roles: string[], status: 'enabled' | 'disabled', created: string, active: string, note = ''): AdminRow => ({
    name,
    source,
    roles,
    allowed_sources: source === 'file' ? ['127.0.0.1/32'] : ['10.0.0.0/24', '127.0.0.1'],
    status,
    created_at: source === 'file' ? '' : created,
    last_active_at: active,
    note: source === 'file' ? '' : note,
  })
  return [
    a('mock-super-admin', 'file', ['super-admin'], 'enabled', '2026-10-01T02:00:00.000Z', '2026-11-22T07:50:00.000Z', '静态应急文件'),
    a('mock-emergency-stopper', 'file', ['emergency-stopper'], 'enabled', '2026-10-01T02:00:00.000Z', '2026-11-22T06:00:00.000Z', '静态应急文件'),
    a('mock-account-admin', 'file', ['account-admin'], 'enabled', '2026-10-01T02:00:00.000Z', '2026-11-21T09:12:00.000Z', '静态应急文件'),
    a('mock-auditor', 'iam', ['auditor'], 'enabled', '2026-11-02T03:00:00.000Z', '2026-11-22T05:30:00.000Z'),
    a('alice.ops', 'iam', ['account-admin'], 'enabled', '2026-11-05T03:00:00.000Z', '2026-11-22T04:10:00.000Z', '客服运营'),
    a('bob.risk', 'iam', ['risk-reader', 'auditor'], 'enabled', '2026-11-06T03:00:00.000Z', '2026-11-20T10:00:00.000Z', '风控分析'),
    a('carol.fund', 'iam', ['adjuster'], 'enabled', '2026-11-08T03:00:00.000Z', '2026-11-19T08:20:00.000Z', '资金'),
    a('dave.old', 'iam', ['mark-operator'], 'disabled', '2026-11-03T03:00:00.000Z', '2026-11-10T08:00:00.000Z', '已离岗'),
    a('erin.settle', 'iam', ['settler'], 'enabled', '2026-11-09T03:00:00.000Z', '', '尚未登录过'),
    a('frank.desk', 'iam', ['custom-desk-view'], 'enabled', '2026-11-12T03:00:00.000Z', '2026-11-21T03:00:00.000Z', '只读台席'),
    a('grace.stop', 'iam', ['custom-stopper'], 'enabled', '2026-11-12T04:00:00.000Z', '2026-11-22T01:00:00.000Z', '夜班停盘'),
    a('heidi.left', 'iam', ['resumer'], 'disabled', '2026-11-04T03:00:00.000Z', '2026-11-12T08:00:00.000Z', '已离岗'),
  ]
}

// 与后端 normalizeFeatures 一致：base 自动补成可看，并按目录顺序排。
function normalizeFeatures(fs: { id: string; tier: FeatureTier }[]): { id: string; tier: 'read' | 'write' }[] {
  const all = fs.some((f) => f.id === 'base') ? fs : [...fs, { id: 'base', tier: 'read' as FeatureTier }]
  return FEATURE_IDS.flatMap((id) => all.filter((f) => f.id === id && f.tier !== 'none').map((f) => ({ id: f.id, tier: f.tier as 'read' | 'write' })))
}
function customRole(name: string, features: [FeatureId, FeatureTier][], created: string): RoleRow {
  const fs = normalizeFeatures(features.map(([id, tier]) => ({ id, tier })))
  return { name, kind: 'custom', status: 'active', features: fs, permissions: permissionsOf(fs), user_count: '0', created_at: created }
}
function seedCustomRoles(): RoleRow[] {
  return [
    customRole('custom-desk-view', [['account.restrict', 'read'], ['user.freeze', 'read'], ['funds.adjust', 'read'], ['risk.view', 'read']], '2026-11-12T02:00:00.000Z'),
    customRole('custom-stopper', [['trade.stop', 'write'], ['pending.cancel', 'write']], '2026-11-12T02:30:00.000Z'),
  ]
}

function builtinRoles(): RoleRow[] {
  const rows: RoleRow[] = Object.keys(ROLES).map((name) => ({
    name,
    kind: 'builtin',
    status: 'active',
    features: Object.entries(ROLE_FEATURES[name] ?? {}).map(([id, tier]) => ({ id, tier: tier as 'read' | 'write' })),
    permissions: [...(ROLES[name as keyof typeof ROLES] as readonly string[])].sort(),
    user_count: '0',
    created_at: '',
  }))
  return rows
}

const OPERATORS = ['mock-emergency-stopper', 'mock-account-admin', 'mock-super-admin', 'mock-mark-operator', 'mock-adjuster', 'mock-resumer', 'mock-settler']
const BUSINESS_ACTIONS: Record<string, { action: string; target: (i: number) => string }> = {
  trade: { action: 'trading.halt', target: (i) => (i % 2 === 0 ? 'trading:platform' : 'trading:BTC-PERP') },
  price: { action: 'mark.set', target: (i) => `mark:ETH-PERP#${i}` },
  account: { action: 'user.freeze', target: (i) => `user:${4200 + i}` },
  funds: { action: 'ledger.adjust', target: (i) => `account:${9000 + i}` },
  sysacct: { action: 'system.account.open', target: (i) => `account:${i}` },
  pending: { action: 'pending.cancel', target: (i) => `intent:${9000000000000000000 - i}` },
  iam: { action: 'iam.createAdmin', target: (i) => `admin:seed-${i}` },
  instrument: { action: 'instrument.list', target: (i) => `instrument:SEED${i}_USDT` },
}

// 60+ 条固定审计记录：覆盖全部业务与全部结果（含 unknown、已发出未确认），时间从新到旧每 7 分钟一条。
function seedAudit(): AuditItem[] {
  const out: AuditItem[] = []
  for (let i = 0; i < 66; i++) {
    const business = AUDIT_BUSINESSES[i % AUDIT_BUSINESSES.length] as string
    const spec = BUSINESS_ACTIONS[business] as { action: string; target: (i: number) => string }
    const result = i % 9 === 4 ? 'unknown' : i % 11 === 6 ? 'sent_unconfirmed' : i % 5 === 2 ? 'failed' : 'applied'
    const at = new Date(Date.parse(SEED_NOW) - i * 7 * 60 * 1000).toISOString()
    out.push({
      at,
      operator: OPERATORS[(i + Math.trunc(i / 7)) % OPERATORS.length] as string,
      business,
      action: spec.action,
      target: spec.target(i),
      ref: `INC-${100 + i}`,
      result,
      request_id: `adm-${hex(`seed${i}`, 6)}${String(i).padStart(3, '0')}`,
      ...(business === 'iam' && i % 2 === 0 ? { high_risk: true } : {}),
    })
  }
  return out
}

function newToken(): string {
  const b = new Uint8Array(32)
  crypto.getRandomValues(b)
  return `adm_${[...b].map((x) => x.toString(16).padStart(2, '0')).join('')}`
}

function digitsToInt(s: string | undefined, dflt: number): number | null {
  if (s === undefined || s === '') return dflt
  if (!/^\d{1,4}$/.test(s)) return null
  let n = 0
  for (const ch of s) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}

// RFC 3339 → 规范的 UTC 毫秒串；解析不了回 null。只做字符串比较，不转数。
function normIso(s: string | undefined): string | null | undefined {
  if (s === undefined) return undefined
  const d = new Date(s)
  return Number.isNaN(d.getTime()) ? null : d.toISOString()
}


export function createMockIamApi(getToken: () => string | null, scenarioOverride?: string): IamApi {
  let scenario = 'normal'
  if (scenarioOverride !== undefined) scenario = scenarioOverride
  else {
    try {
      const v = new URLSearchParams(window.location.search).get('scenario')
      if (isScenario(v)) scenario = v
    } catch {
      // 没有 window：按正常场景
    }
  }

  const admins = seedAdmins()
  const customRoles = seedCustomRoles()
  const audit = seedAudit()
  const seen = new Map<string, { digest: string; resp: IamWriteResponse }>()
  let clock = 0

  function who(): { operator: string; permissions: ReadonlySet<string> } {
    const t = getToken() ?? ''
    if (t === 'mock:down') throw new UnreachableError()
    if (t === 'mock:bad') throw new BadResponseError(502, 'not JSON')
    const m = /^mock:(.+)$/.exec(t)
    const list = m?.[1]?.split(',') ?? []
    if (list.length === 0 || !list.every(isRole)) throw err(401, ERR_AUTH_FAILED, 'authentication failed')
    const w = whoamiFor(list)
    return { operator: w.operator, permissions: new Set(w.permissions) }
  }
  function need(permission: string): { operator: string; permissions: ReadonlySet<string> } {
    const w = who()
    if (!w.permissions.has(permission)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
    return w
  }
  function nowIso(): string {
    clock += 1
    // 每次调用往后走 1 秒，保证新记录严格晚于种子且彼此有序
    return new Date(Date.parse('2026-11-22T09:00:00.000Z') + clock * 1000).toISOString()
  }
  async function readGate(): Promise<void> {
    if (scenario === 'down') throw new UnreachableError()
    if (scenario === 'slow') await new Promise((r) => setTimeout(r, SLOW_MS))
  }

  function allRoles(): RoleRow[] {
    const rows = [...builtinRoles(), ...customRoles]
    return rows.map((r) => ({ ...structuredClone(r), user_count: String(admins.filter((a) => a.roles.includes(r.name)).length) }))
  }
  function permsOfRoles(names: readonly string[]): string[] {
    const rs = allRoles()
    return [...new Set(names.flatMap((n) => rs.find((r) => r.name === n)?.permissions ?? []))]
  }

  // ---- 写的共同部分：失败场景、权限、幂等 ----
  async function forced(op: IamOperationId, o: IamWriteOpts): Promise<string> {
    const sc = scenario
    const w = who()
    if (sc === 'write-2013') throw err(401, ERR_AUTH_FAILED, 'operator authentication failed')
    if (sc === 'write-2014' || !w.permissions.has(IAM_OPERATIONS[op].permission)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
    if (sc === 'write-down') throw new UnreachableError()
    if (sc === 'write-timeout') {
      await new Promise<void>((_resolve, reject) => {
        const t = setTimeout(() => reject(new UnreachableError()), WRITE_TIMEOUT_MS)
        o.signal?.addEventListener('abort', () => {
          clearTimeout(t)
          reject(new DOMException('aborted', 'AbortError'))
        })
      })
    }
    if (sc === 'write-3014') throw err(429, 3014, 'write rate limit exceeded', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '2000' })
    if (sc === 'write-6002') throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
    if (sc === 'write-6003') throw err(409, 6003, 'the previous request with this key is still being processed', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '500', data: [{ name: 'request_id', value: 'adm-9c3e42' }] })
    if (sc === 'write-audit-degraded') throw err(503, 9001, 'audit is degraded: the request was refused', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'audit_degraded' })
    if (sc === 'write-unavailable') throw err(503, 9001, 'the account authority is unreachable', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'unavailable' })
    if (sc === 'write-internal') throw err(503, 9001, 'request could not be planned', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'internal' })
    return w.operator
  }
  const rule = (reason: string): ApiError => err(409, ERR_IAM_RULE, `IAM rule rejected: ${reason}`, { retry: 'RETRY_AFTER_OWN_ACTION', reason })
  const bad = (msg: string): ApiError => err(422, 1001, msg)

  async function write(op: IamOperationId, pathArgs: Record<string, string>, body: unknown, o: IamWriteOpts, apply: (operator: string) => { resp: Omit<IamWriteResponse, 'replayed' | 'audit_degraded' | 'token_shown_before'>; target: string; perms: string[] }): Promise<IamWriteResponse> {
    const operator = await forced(op, o)
    const derived = `adm-${hex(`${operator}|${op}|${JSON.stringify(pathArgs)}|${o.idempotencyKey}`, 6)}`
    const digest = JSON.stringify([op, pathArgs, body])
    const prior = seen.get(derived)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
      // 重放：令牌不再出现，提示重置（admin-iam.md §6）
      const { password: _gone, ...rest } = structuredClone(prior.resp)
      void _gone
      return { ...rest, replayed: true, password_shown_before: prior.resp.password_issued === true, token_shown_before: prior.resp.token_issued }
    }
    const { resp, target, perms } = apply(operator)
    const full: IamWriteResponse = { ...resp, password_issued: resp.password !== undefined, high_risk: resp.high_risk || isHighRisk(perms), replayed: false, audit_degraded: false, token_shown_before: false }
    // 重放表里不留令牌：令牌只存在于这一次返回值里
    const { password: _t, ...kept } = full
    void _t
    seen.set(derived, { digest, resp: kept as IamWriteResponse })
    audit.push({ at: nowIso(), operator, business: 'iam', action: `iam.${op}`, target, ref: (body as { ref?: string }).ref ?? '', result: 'applied', request_id: derived, ...(full.high_risk ? { high_risk: true } : {}) })
    return full
  }

  function checkRoles(names: string[]): void {
    if (names.length === 0) throw bad('roles must name at least one role')
    const rs = allRoles()
    for (const n of names) {
      if (!rs.some((x) => x.name === n)) throw bad(`roles: unknown role ${n}`)
    }
    if (conflictsOf(permsOfRoles(names), CONFLICT_PAIRS).length > 0) throw rule('exclusion_violation')
  }
  function checkSources(list: readonly string[] | undefined): void {
    const p = sourcesProblem(list ?? [])
    if (p !== '') throw rule(p)
  }
  // 后端顺序：先看是不是静态文件操作员（file_managed），再看是否存在（404），自己改自己放在规则里。
  function adminForWrite(name: string): AdminRow {
    const a = admins.find((x) => x.name === name)
    if (a?.source === 'file') throw rule('file_managed')
    if (!a) throw err(404, 1017, 'no such administrator')
    return a
  }
  // 变更后的有效快照里，启用且持有某权限的管理员不得归零（原来有、之后没有＝拒绝）。
  function keepHolders(next: readonly AdminRow[]): void {
    const holds = (list: readonly AdminRow[], perm: string): number => list.filter((a) => a.status === 'enabled' && permsOfRoles(a.roles).includes(perm)).length
    if (holds(admins, 'iam.write') > 0 && holds(next, 'iam.write') === 0) throw rule('last_super_admin')
    if (holds(admins, 'trading.halt') > 0 && holds(next, 'trading.halt') === 0) throw rule('last_halt_holder')
  }
  function checkFeatures(features: RoleBody['features']): { id: string; tier: 'read' | 'write' }[] {
    if (features.length === 0) throw bad('features: give at least one feature')
    const seen = new Set<string>()
    for (const f of features) {
      const grantable = f.id === 'base' || (GRANTABLE_ROW_IDS as readonly string[]).includes(f.id)
      if (!grantable) throw bad(`features: unknown feature ${f.id}`)
      if ((f.tier as string) === 'none') throw bad(`features: ${f.id}: tier must be read or write (leave a feature out for none)`)
      if (f.id === 'base' ? f.tier !== 'read' : !allowedTiers(f.id as FeatureId).includes(f.tier)) throw bad(`features: ${f.id} cannot be set to ${f.tier}`)
      if (seen.has(f.id)) throw bad(`features: ${f.id} twice`)
      seen.add(f.id)
    }
    const norm = normalizeFeatures(features)
    if (conflictsOf(permissionsOf(norm), CONFLICT_PAIRS).length > 0) throw rule('exclusion_violation')
    return norm
  }

  function page(source: AuditItem[], q: AuditQuery, forbidOperator: boolean): AuditResponse {
    if (forbidOperator && q.operator !== undefined) throw bad('operator is not accepted here')
    const from = normIso(q.from)
    const to = normIso(q.to)
    if (from === null || to === null) throw bad('bad time')
    if (from !== undefined && to !== undefined && from > to) throw bad('from is after to')
    if (q.business !== undefined && !(AUDIT_BUSINESSES as readonly string[]).includes(q.business)) throw bad('unknown business')
    const limit = digitsToInt(q.limit, 50)
    if (limit === null || limit < 1 || limit > 200) throw bad('limit must be 1-200')
    const key = (r: AuditItem): string => `${r.at}|${r.request_id}`
    if (q.cursor !== undefined && q.cursor !== '' && !/^\d{4}-.*\|.+$/.test(q.cursor)) throw bad('bad cursor')
    const sorted = [...source].sort((a, b) => (key(a) < key(b) ? 1 : key(a) > key(b) ? -1 : 0))
    const rows = sorted.filter(
      (r) =>
        (from === undefined || r.at >= from) &&
        (to === undefined || r.at < to) &&
        (q.business === undefined || q.business === '' || r.business === q.business) &&
        (q.operator === undefined || q.operator === '' || r.operator === q.operator) &&
        (q.cursor === undefined || q.cursor === '' || key(r) < q.cursor),
    )
    const items = scenario === 'empty' ? [] : rows.slice(0, limit)
    const more = scenario !== 'empty' && rows.length > items.length
    const last = items[items.length - 1]
    return { items: structuredClone(items), next_cursor: more && last ? key(last) : '', has_more: more, audit_degraded: scenario === 'audit_degraded' }
  }

  return {
    async catalog(): Promise<IamCatalog> {
      await readGate()
      need('iam.read')
      return { conflict_pairs: structuredClone(CONFLICT_PAIRS) }
    },
    async admins(): Promise<AdminsResponse> {
      await readGate()
      need('iam.read')
      return { items: structuredClone(scenario === 'empty' ? admins.filter((a) => a.source === 'file') : admins) }
    },
    async roles(): Promise<RolesResponse> {
      await readGate()
      need('iam.read')
      return { items: allRoles() }
    },

    createAdmin: (b: CreateAdminRequest, o) =>
      write('createAdmin', {}, b, o, () => {
        if (!IAM_NAME_RE.test(b.name)) throw bad('name must be 1-64 of [a-z0-9._-]')
        if (b.note.length > 128) throw bad('note must be at most 128 characters')
        checkRoles(b.roles)
        if (admins.some((a) => a.name === b.name)) throw rule('name_taken')
        checkSources(b.allowed_sources)
        const row: AdminRow = { name: b.name, source: 'iam', roles: [...b.roles], allowed_sources: [...new Set(b.allowed_sources)], status: 'enabled', created_at: nowIso(), last_active_at: '', note: b.note }
        admins.push(row)
        // 令牌由服务端生成；只在这一次回执里
        return { resp: { ref: b.ref, high_risk: false, password: newToken(), token_issued: true, admin: structuredClone(row) }, target: `admin:${b.name}`, perms: permsOfRoles(b.roles) }
      }),
    setAdminRoles: (name: string, b: SetAdminRolesRequest, o) =>
      write('setAdminRoles', { name }, b, o, (operator) => {
        const a = adminForWrite(name)
        if (b.roles === undefined && b.allowed_sources === undefined) throw bad('give roles, allowed_sources or both')
        if (b.roles !== undefined) checkRoles(b.roles)
        if (b.allowed_sources !== undefined) checkSources(b.allowed_sources)
        const roles = b.roles ?? a.roles
        const next = admins.map((x) => (x.name === name ? { ...x, roles: [...roles] } : x))
        keepHolders(next)
        if (name === operator) {
          if (b.roles !== undefined && (b.roles.length !== a.roles.length || !b.roles.every((r) => a.roles.includes(r)))) throw rule('self_change')
          if (b.allowed_sources !== undefined && !sourcesContain(b.allowed_sources, '127.0.0.1')) throw rule('sources_invalid')
        }
        const widened = b.allowed_sources !== undefined && b.allowed_sources.some((s) => !sourcesContain(a.allowed_sources, s.split('/')[0] ?? s))
        const perms = permsOfRoles(roles)
        a.roles = [...roles]
        if (b.allowed_sources !== undefined) a.allowed_sources = [...new Set(b.allowed_sources)]
        return { resp: { ref: b.ref, high_risk: !!b.reset_password || (widened && isHighRisk(perms)), ...(b.reset_password ? { password: newToken() } : {}), token_issued: !!b.reset_password, admin: structuredClone(a) }, target: `admin:${name}`, perms: [] }
      }),
    disableAdmin: (name: string, b: AdminSwitchRequest, o) =>
      write('disableAdmin', { name }, b, o, (operator) => {
        const a = adminForWrite(name)
        keepHolders(admins.map((x) => (x.name === name ? { ...x, status: 'disabled' as const } : x)))
        if (name === operator) throw rule('self_change')
        a.status = 'disabled'
        return { resp: { ref: b.ref, high_risk: false, token_issued: false, admin: structuredClone(a) }, target: `admin:${name}`, perms: [] }
      }),
    enableAdmin: (name: string, b: AdminSwitchRequest, o) =>
      write('enableAdmin', { name }, b, o, () => {
        const a = adminForWrite(name)
        a.status = 'enabled'
        // 启用持高危权限者记高危
        return { resp: { ref: b.ref, high_risk: false, token_issued: false, admin: structuredClone(a) }, target: `admin:${name}`, perms: permsOfRoles(a.roles) }
      }),
    createRole: (b: RoleBody, o) =>
      write('createRole', {}, b, o, () => {
        if (!IAM_NAME_RE.test(b.name)) throw bad('name must be 1-64 of [a-z0-9._-]')
        const features = checkFeatures(b.features)
        if (allRoles().some((r) => r.name === b.name)) throw rule('name_taken')
        const row: RoleRow = { name: b.name, kind: 'custom', status: 'active', features, permissions: permissionsOf(features), user_count: '0', created_at: nowIso() }
        customRoles.push(row)
        return { resp: { ref: b.ref, high_risk: false, token_issued: false, role: structuredClone(row) }, target: `role:${b.name}`, perms: row.permissions }
      }),
    updateRole: (name: string, b: RoleBody, o) =>
      write('updateRole', { role: name }, b, o, (operator) => {
        if (b.name !== '' && b.name !== name) throw bad('name, when given, must be the role in the path')
        const features = checkFeatures(b.features)
        const r = customRoles.find((x) => x.name === name)
        if (!r) throw err(404, 1017, 'no such custom role (the compiled roles cannot be changed)')
        // 不得编辑自己所持有的自定义角色（否则可间接给自己加权限）
        if (admins.some((a) => a.name === operator && a.roles.includes(name))) throw rule('self_change')
        const perms = permissionsOf(features)
        // 改角色对所有持有者重算，任一违规整体拒绝
        for (const a of admins.filter((x) => x.roles.includes(name))) {
          const union = new Set([...permsOfRoles(a.roles.filter((n) => n !== name)), ...perms])
          if (conflictsOf(union, CONFLICT_PAIRS).length > 0) throw rule('exclusion_violation')
        }
        r.features = features
        r.permissions = perms
        return { resp: { ref: b.ref, high_risk: false, token_issued: false, role: structuredClone(r) }, target: `role:${name}`, perms }
      }),

    async myHistory(q): Promise<AuditResponse> {
      await readGate()
      const w = who()
      return page(audit.filter((r) => r.operator === w.operator), q, true)
    },
    async auditRecords(q): Promise<AuditResponse> {
      await readGate()
      need('audit.read')
      return page(audit, q, false)
    },
  }
}
