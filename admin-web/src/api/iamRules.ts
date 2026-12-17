import { FEATURES, type FeatureId, type FeatureTier } from './generated/features.ts'
import type { ConflictPair } from './iam.ts'

// 角色／管理员的规则判断（admin-iam.md §3）：纯函数，前端先挡与 mock 共用；后端也会挡，两处都有。

// 功能项→档位 编译成权限集合：read 授 R，write 授 R∪W，none 不授。
export function permissionsOf(tiers: readonly { id: string; tier: FeatureTier }[]): string[] {
  const out = new Set<string>()
  for (const { id, tier } of tiers) {
    const def = FEATURES[id as FeatureId] as (typeof FEATURES)[FeatureId] | undefined
    if (!def || tier === 'none') continue
    for (const p of def.read) out.add(p)
    if (tier === 'write') for (const p of def.write) out.add(p)
  }
  return [...out].sort()
}

// 角色矩阵的行：目录去掉总是可读的 base；iam、mark.override、later.read 仍列出但 allowedTiers 只给「不可看」（后端同样不许）。
export const GRANTABLE_ROW_IDS: readonly FeatureId[] = (Object.keys(FEATURES) as FeatureId[]).filter((id) => id !== 'base')

// 某功能项在自定义角色里能选哪几档：只读项没有 write；只写项没有 read；预留与仅编译角色可授的项只能「不可看」。
export function allowedTiers(id: FeatureId): FeatureTier[] {
  const d = FEATURES[id]
  if (d.noGrant || d.compiledOnly) return ['none']
  if (d.readOnly) return ['none', 'read']
  if (d.writeOnly) return ['none', 'write']
  return ['none', 'read', 'write']
}

// 并集里同时出现一对互斥权限的两侧：返回命中的那几对（空＝没有互斥）。
export function conflictsOf(perms: Iterable<string>, pairs: readonly ConflictPair[]): ConflictPair[] {
  const have = new Set(perms)
  // 2026-11-23：持有 iam.write（只有编译角色 super-admin）豁免互斥，与后端 checkExclusion 一致。
  if (have.has('iam.write')) return []
  return pairs.filter((p) => p.left.some((x) => have.has(x)) && p.right.some((x) => have.has(x)))
}

// 高危：业务写权限、审计读、iam.*（admin-iam.md §4「高危权限」，与后端 highRiskPerm 一致）。
const WRITE_PERMS = new Set(Object.values(FEATURES).flatMap((d) => d.write))
export function isHighRisk(perms: Iterable<string>): boolean {
  for (const p of perms) if (WRITE_PERMS.has(p) || p === 'audit.read' || p === 'iam.read' || p === 'iam.write') return true
  return false
}
export const BUSINESS_WRITE_PERMISSIONS: readonly string[] = [...WRITE_PERMS].filter((p) => p !== 'iam.write').sort()

// 功能项名字的 i18n 键（键名里不放点号，点号换成下划线）。
export const featureLabelKey = (id: string): string => `iam.features.${id.replace('.', '_')}`

// 管理员名与角色名：与后端 operatorName 同一正则。
export const IAM_NAME_RE = /^[a-z0-9._-]{1,64}$/

// 来源白名单的前端先挡（后端 ParseSources 的子集：格式、至少一项、至多 20 项、拒 /0；后端仍会再验，并规整单地址为 /32、/128）。
// 一行一项：CIDR（主机位须为零，IPv4 在此核对）或单地址。返回问题码，空串＝通过。
export const MAX_SOURCES = 20
export type SourcesProblem = '' | 'sources_required' | 'sources_invalid'

// 纯数字串（≤3 位）转整数：不经 Number／parseInt（项目守卫）。
function digits(t: string): number {
  let n = 0
  for (const ch of t) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}
const V4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/
function v4Num(a: string): number | null {
  const m = V4.exec(a)
  if (!m) return null
  let n = 0
  for (let i = 1; i <= 4; i++) {
    const part = m[i] as string
    if (part.length > 1 && part.startsWith('0')) return null
    const o = digits(part)
    if (o > 255) return null
    n = n * 256 + o
  }
  return n
}
function isV6(a: string): boolean {
  if (!/^[0-9a-fA-F:.]+$/.test(a) || !a.includes(':')) return false
  const dbl = a.split('::')
  if (dbl.length > 2) return false
  const groups = a.split(':').filter((g) => g !== '')
  if (groups.length > 8) return false
  return groups.every((g, i) => (g.includes('.') ? i === groups.length - 1 && v4Num(g) !== null : /^[0-9a-fA-F]{1,4}$/.test(g))) && (dbl.length === 2 || groups.length === 8)
}
function sourceOk(item: string): boolean {
  const slash = item.indexOf('/')
  if (slash < 0) return v4Num(item) !== null || isV6(item)
  const addr = item.slice(0, slash)
  const bitsText = item.slice(slash + 1)
  if (!/^\d{1,3}$/.test(bitsText)) return false
  const bits = digits(bitsText)
  if (bits === 0) return false
  const n = v4Num(addr)
  if (n !== null) {
    if (bits > 32) return false
    // 主机位须为零
    const host = 32 - bits
    return host === 0 || n % 2 ** host === 0
  }
  return isV6(addr) && bits <= 128
}
export function sourcesProblem(list: readonly string[]): SourcesProblem {
  if (list.length === 0) return 'sources_required'
  if (list.length > MAX_SOURCES) return 'sources_invalid'
  return list.every(sourceOk) ? '' : 'sources_invalid'
}
// 文本框（每行一项）→ 列表：去首尾空白、丢空行。
export function parseSourcesText(text: string): string[] {
  return text.split('\n').map((l) => l.trim()).filter((l) => l !== '')
}
// 名单是否含某个 IPv4 地址（mock 用：把「当前来源」当 127.0.0.1）；IPv6 只做字面比较。
export function sourcesContain(list: readonly string[], addr: string): boolean {
  const a = v4Num(addr)
  return list.some((item) => {
    const [base = '', bitsText] = item.split('/')
    if (a === null) return base === addr
    const b = v4Num(base)
    if (b === null) return false
    const host = 32 - (bitsText === undefined ? 32 : digits(bitsText))
    return Math.floor(a / 2 ** host) === Math.floor(b / 2 ** host)
  })
}
