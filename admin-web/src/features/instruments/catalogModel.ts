// 合约目录读口与登记／上币／下币回执的页面侧整理（纯函数）。目录原样给出的 items／adopted_by 是 unknown，这里逐项收窄，认不出的丢弃。

import type { InstrumentRiskSection } from '../../api/generated/adminApi.ts'
import { parseRisk } from './riskForm.ts'

export interface CatalogItem {
  symbol: string
  status: string
  base: string | null
  quote: string | null
  // 产品类型：永续（PERPETUAL）上币要填资金费，交割（FUTURE）不填；目录没给或认不出就是 undefined
  product?: 'PERPETUAL' | 'FUTURE'
  // 目录自己记的交易模式（OPEN／HALTED／CLOSE_ONLY；已登记为 HALTED）：不是 riskd 各组当前的暂停状态；目录没给或认不出就是 undefined。
  tradingMode?: 'OPEN' | 'HALTED' | 'CLOSE_ONLY'
  // 以下字段是「修改参数」用的：目录没给（旧版或别的目录）就是 undefined，页面据此隐藏或禁用修改按钮。
  // 拥有该合约的撮合实例（目录归属表；目录没给或为 0＝没有归属行）：登记后永不可改
  matcherInstance?: number
  tick?: string
  step?: string
  revision?: string
  priceScale?: number
  qtyScale?: number
  minPrice?: string
  maxPrice?: string
  limitTifs?: number
  marketTifs?: number
  limit?: QtyRule
  market?: QtyRule
  // 当前的风险参数：只有已上币（含下币登记中）且库里存有参数的合约才有
  risk?: InstrumentRiskSection
}

export interface QtyRule {
  step: string
  min: string
  max: string
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

const DEC = /^(0|[1-9][0-9]{0,29})(\.[0-9]{1,18})?$/
const decStr = (v: unknown): string | undefined => (typeof v === 'string' && DEC.test(v) ? v : undefined)
const intOf = (v: unknown): number | undefined => (typeof v === 'number' && Number.isInteger(v) && v >= 0 ? v : undefined)
function qtyRule(v: unknown): QtyRule | undefined {
  if (!isObj(v)) return undefined
  const step = decStr(v['step'])
  const min = decStr(v['min'])
  const max = decStr(v['max'])
  return step !== undefined && min !== undefined && max !== undefined ? { step, min, max } : undefined
}

export function parseItems(items: readonly unknown[] | undefined): CatalogItem[] {
  const out: CatalogItem[] = []
  for (const it of items ?? []) {
    if (!isObj(it) || typeof it['symbol'] !== 'string' || it['symbol'] === '') continue
    const str = (k: string): string | null => (typeof it[k] === 'string' ? (it[k] as string) : null)
    const item: CatalogItem = { symbol: it['symbol'], status: str('status') ?? 'unknown', base: str('base'), quote: str('quote') }
    const mode = it['trading_mode']
    const product = it['product']
    const extra: Partial<CatalogItem> = {
      product: product === 'PERPETUAL' || product === 'FUTURE' ? product : undefined,
      tradingMode: mode === 'OPEN' || mode === 'HALTED' || mode === 'CLOSE_ONLY' ? mode : undefined,
      matcherInstance: ((): number | undefined => {
        const n = intOf(it['matcher_instance'])
        return n !== undefined && n > 0 && n <= 65535 ? n : undefined
      })(),
      tick: decStr(it['tick']),
      step: decStr(it['step']),
      revision: typeof it['revision'] === 'string' && /^[1-9][0-9]{0,17}$/.test(it['revision']) ? it['revision'] : undefined,
      priceScale: intOf(it['price_scale']),
      qtyScale: intOf(it['qty_scale']),
      minPrice: decStr(it['min_price']),
      maxPrice: decStr(it['max_price']),
      limitTifs: intOf(it['limit_tifs']),
      marketTifs: intOf(it['market_tifs']),
      limit: qtyRule(it['limit']),
      market: qtyRule(it['market']),
      risk: parseRisk(it['risk']),
    }
    for (const [k, v] of Object.entries(extra)) if (v !== undefined) (item as unknown as Record<string, unknown>)[k] = v
    out.push(item)
  }
  return out.sort((a, b) => (a.symbol < b.symbol ? -1 : a.symbol > b.symbol ? 1 : 0))
}

export interface AdoptionFact {
  subsystem: string
  // 这个子系统报告采用的 release_id 与本次发布的 release_id 一致（且不为空）
  adopted: boolean
  // 该子系统自己报告的 release_id（缺失为空串，仅用于显示）
  release: string
}

// 采用事实：逐个子系统列出 adopted_by 里报告的项（子系统名取自项本身，不用写死的集合判断「全部采用」）。
// 本次发布的 release_id 为空（缺失、空串）一律判未采用；缺失、空数组都按「尚无子系统报告」。
export function adoptionFacts(adopted: readonly unknown[] | undefined, releaseId: string | undefined | null): AdoptionFact[] {
  const out = new Map<string, AdoptionFact>()
  for (const a of adopted ?? []) {
    if (!isObj(a) || typeof a['subsystem'] !== 'string' || a['subsystem'] === '') continue
    const rel = typeof a['release_id'] === 'string' ? a['release_id'] : ''
    const ok = !!releaseId && rel === releaseId
    const prev = out.get(a['subsystem'])
    if (!prev || (ok && !prev.adopted)) out.set(a['subsystem'], { subsystem: a['subsystem'], adopted: ok, release: rel })
  }
  return [...out.values()]
}

// 内容哈希只显示前缀（完整值放 title）。
export const hashPrefix = (h: string): string => (h.length > 16 ? `${h.slice(0, 16)}…` : h)

// 拒绝原因使用目录原值；已知原因有中英文案，其他原因由 refusedReason.other 显示。
// 与后端 internal/adminapi/catalogpkg 的 Reason* 及 admin-openapi.json 的原因集合一致（由单元用例钉住）。
export const KNOWN_REFUSALS = [
  'symbol_exists',
  'invalid_instrument',
  'unknown_asset',
  'asset_exists',
  'asset_capacity',
  'not_registered',
  'already_listed',
  'symbol_not_found',
  'not_listed',
  'not_delisting',
  'already_delisting',
  'already_delisted',
  'invalid_mode',
  'request_id_conflict',
  'not_bootstrapped',
  'catalog_not_superset',
  'invalid_request',
  'not_updatable',
  'no_change',
  'revision_conflict',
  'instrument_not_halted',
  'tick_not_refinement',
  'step_not_refinement',
  'price_band_narrowed',
  'min_qty_raised',
  'already_bootstrapped',
  'unknown_matcher_instance',
  'route_conflict',
  'funding_interval_fixed',
  'no_risk_section',
] as const

// adminapid 自己的发布闸门词（不在 catalogpkg 的 Reason* 里）：下币终步，有风控权威端点还不能应用最终下币这一步，在写目录之前拒绝。
export const GATE_REFUSALS = ['final_delist_unsupported', 'retirement_base_changed'] as const
