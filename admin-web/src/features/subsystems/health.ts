import type { SubsystemHealth, SubsystemItem } from '../../api/generated/adminApi.ts'
import type { PillStatus } from '../../shared/ui/index.ts'

// 子系统健康（GET /api/pri/v1/admin/subsystems 里的 health）的纯逻辑。后端不剥控制字符，所以凡是来自子系统的文本
// （details 键值、reasons、source）显示前一律经 cleanText；模板里只许用 {{ }} 纯文本插值，禁止 v-html。
export type HealthStatus = SubsystemHealth['status']
export type ProbeError = NonNullable<SubsystemHealth['probe_error']>

export const HEALTH_PILL: Record<HealthStatus, PillStatus> = { ok: 'healthy', degraded: 'unreachable', down: 'unhealthy', unknown: 'neutral' }

// 严重度：down > degraded > unknown > ok（unknown 不当正常，也不算故障）。
const RANK: Record<HealthStatus, number> = { down: 3, degraded: 2, unknown: 1, ok: 0 }
export const worse = (a: HealthStatus, b: HealthStatus): HealthStatus => (RANK[b] > RANK[a] ? b : a)

export const PLACEHOLDER = '�'

// 控制字符（C0、DEL、C1）换成占位符；逐字符判断，不用正则，避免 no-control-regex。
export function cleanText(s: string): string {
  let out = ''
  for (const ch of s) {
    const c = ch.codePointAt(0) ?? 0
    out += c < 0x20 || (c >= 0x7f && c <= 0x9f) ? PLACEHOLDER : ch
  }
  return out
}

// 摘要值过长且中间没有空白（摘要、哈希这类）时只显示头 8 尾 4，完整值由界面放进 title；不超过阈值或带空白的原样返回。
export const SHORT_VALUE_MAX = 16
export function shortValue(v: string): string {
  const cs = Array.from(v)
  if (cs.length <= SHORT_VALUE_MAX || /\s/.test(v)) return v
  return `${cs.slice(0, 8).join('')}…${cs.slice(-4).join('')}`
}

// 一个成员（或单成员子系统）的健康；members 在类型里是宽泛的 Record，这里收窄并丢掉不合形的项。
export interface MemberHealth {
  site?: string
  source: string
  status: HealthStatus
  probeError?: ProbeError
  since?: string
  reasons: string[]
  details: [string, string][]
  detailsTruncated: boolean
  checkedAt?: string
}

const STATUSES: readonly string[] = ['ok', 'degraded', 'down', 'unknown']
const PROBE_ERRORS: readonly string[] = ['unreachable', 'timeout', 'bad_response', 'unauthorized', 'not_supported']
const str = (v: unknown): v is string => typeof v === 'string'

export function toMember(h: Partial<SubsystemHealth> | Record<string, unknown>): MemberHealth {
  const r = h as Record<string, unknown>
  const status = str(r['status']) && STATUSES.includes(r['status']) ? (r['status'] as HealthStatus) : 'unknown'
  const det = r['details'] && typeof r['details'] === 'object' ? Object.entries(r['details'] as Record<string, unknown>) : []
  return {
    ...(str(r['site']) && r['site'] ? { site: cleanText(r['site']) } : {}),
    source: str(r['source']) ? cleanText(r['source']) : '',
    status,
    ...(str(r['probe_error']) && PROBE_ERRORS.includes(r['probe_error']) ? { probeError: r['probe_error'] as ProbeError } : {}),
    ...(str(r['since']) && r['since'] !== '' ? { since: r['since'] } : {}),
    reasons: Array.isArray(r['reasons']) ? r['reasons'].filter(str).map(cleanText) : [],
    details: det.map(([k, v]) => [cleanText(k), cleanText(str(v) ? v : String(v))] as [string, string]),
    detailsTruncated: r['details_truncated'] === true,
    ...(str(r['checked_at']) ? { checkedAt: r['checked_at'] } : {}),
  }
}

export interface SubsystemHealthView extends MemberHealth {
  members: MemberHealth[]
}

export function healthView(h: SubsystemHealth): SubsystemHealthView {
  const members = Array.isArray(h.members) ? h.members.map(toMember) : []
  return { ...toMember(h), members }
}

// 已配置（configured）且后端给了 health 的子系统才有健康；没有就是「无」，不补。
export function itemHealth(it: SubsystemItem): SubsystemHealthView | null {
  return it.configured && it.health ? healthView(it.health) : null
}

// 总览汇总：只统计已配置且探测到的子系统（health 存在）。unknown（含「暂不支持」）不计入故障。
export interface HealthCounts {
  probed: number
  down: number
  degraded: number
  unknown: number
}
export function countHealth(list: readonly SubsystemItem[]): HealthCounts {
  const c: HealthCounts = { probed: 0, down: 0, degraded: 0, unknown: 0 }
  for (const it of list) {
    const h = itemHealth(it)
    if (!h) continue
    c.probed++
    if (h.status === 'down') c.down++
    else if (h.status === 'degraded') c.degraded++
    else if (h.status === 'unknown') c.unknown++
  }
  return c
}

// 相对时间：用 Intl.RelativeTimeFormat；解析不了返回 null（调用方显示「—」）。
// 检查时间距今超过这个值（毫秒）就显示「数据已过期」。
export const HEALTH_STALE_MS = 15_000
export function isStaleCheck(iso: string | undefined, nowMs: number): boolean {
  const t = iso ? Date.parse(iso) : NaN
  return Number.isFinite(t) && nowMs - t > HEALTH_STALE_MS
}

export function relativeTime(iso: string | undefined, nowMs: number, locale: string): string | null {
  if (!iso) return null
  const t = Date.parse(iso)
  if (!Number.isFinite(t)) return null
  const sec = Math.round((t - nowMs) / 1000)
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' })
  const abs = Math.abs(sec)
  if (abs < 60) return rtf.format(sec, 'second')
  if (abs < 3600) return rtf.format(Math.round(sec / 60), 'minute')
  if (abs < 86400) return rtf.format(Math.round(sec / 3600), 'hour')
  return rtf.format(Math.round(sec / 86400), 'day')
}
