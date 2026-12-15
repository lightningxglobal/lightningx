// 下单前限制：GET /api/v1/risk-params（能力 risk-params，需要 read 范围的凭据）。
// 契约：docs/web-api/openapi.yaml 的 RiskParamsResponse / RiskParamsItem / RiskBracket。
// 这些值只用于下单前预校验，是否被拒以风控判定为准——不要据此硬阻止提交。
import { V1 } from '../apiPaths'
import { parseFixed } from '../shared/format/fixed'
import { decFromWire, type Dec } from './accountRead'
import { request } from './client'

type Obj = Record<string, unknown>

function obj(v: unknown, path: string): Obj {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new Error(`${path} 应为对象`)
  return v as Obj
}

function field(o: Obj, key: string, path: string): unknown {
  if (!Object.hasOwn(o, key)) throw new Error(`${path}.${key} 缺失`)
  return o[key]
}

function str(o: Obj, key: string, path: string): string {
  const v = field(o, key, path)
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串，实际 ${typeof v}`)
  return v
}

function smallInt(o: Obj, key: string, path: string): number {
  const v = field(o, key, path)
  if (typeof v !== 'number' || !Number.isSafeInteger(v)) throw new Error(`${path}.${key} 应为整数`)
  return v
}

/** 必填但可为 null 的整数：键必须在，null 表示没有配置上限。 */
function nullableInt(o: Obj, key: string, path: string): number | null {
  return field(o, key, path) === null ? null : smallInt(o, key, path)
}

function list(o: Obj, key: string, path: string): unknown[] {
  const v = field(o, key, path)
  if (!Array.isArray(v)) throw new Error(`${path}.${key} 应为数组（空列表也要显式给出 []）`)
  return v
}

export interface RiskBracket {
  /** 该档的名义额上限，单位是所属合约的 asset。 */
  notionalUpTo: Dec
  maxLeverage: number
}

export interface MarketOrderRules {
  protectionBandBps: number
  minQty: Dec
  maxQty: Dec
  qtyStep: Dec
}

export interface RiskParamsItem {
  symbol: string
  /** 限价带，整数基点；null 表示没有限价带。 */
  limitBandBps: number | null
  asset: string
  assetScale: number
  /** 单笔名义额上限（单位 asset）；null 表示没有上限。 */
  maxOrderNotional: Dec | null
  /** 该合约两个方向合计的挂单数上限；null 表示未配置。 */
  maxOpenOrders: number | null
  defaultLeverage: number
  maxLeverage: number
  /** 名义额上限升序。 */
  brackets: RiskBracket[]
  marketOrder?: MarketOrderRules
}

export interface RiskParams {
  releaseId: bigint
  paramsHashPrefix: string
  /** 整段为 null 表示没有账户级上限。 */
  accountLimits: { maxOpenOrders: number } | null
  hardMaxOpenOrdersPerSide: number
  items: RiskParamsItem[]
}

function bracket(v: unknown, path: string): RiskBracket {
  const o = obj(v, path)
  return {
    notionalUpTo: decFromWire(str(o, 'notional_up_to', path), `${path}.notional_up_to`),
    maxLeverage: smallInt(o, 'max_leverage', path),
  }
}

// A bad optional capability must not make the limit-order parameters unavailable.
function marketOrderRules(raw: unknown): MarketOrderRules | undefined {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return undefined
  const config = raw as Obj
  const band = config['protection_band_bps']
  if (config['enabled'] !== true || typeof band !== 'number' || !Number.isInteger(band) || band <= 0 || band >= 10_000) return undefined
  const path = 'market_order'
  try {
    const minQty = decFromWire(str(config, 'min_qty', path), path)
    const maxQty = decFromWire(str(config, 'max_qty', path), path)
    const qtyStep = decFromWire(str(config, 'qty_step', path), path)
    if (minQty.scale !== maxQty.scale || minQty.scale !== qtyStep.scale || qtyStep.value <= 0n ||
        minQty.value < qtyStep.value || maxQty.value < minQty.value ||
        minQty.value % qtyStep.value !== 0n || maxQty.value % qtyStep.value !== 0n) return undefined
    return { protectionBandBps: band, minQty, maxQty, qtyStep }
  } catch {
    return undefined
  }
}

function item(v: unknown, path: string): RiskParamsItem {
  const o = obj(v, path)
  const marketOrder = marketOrderRules(o['market_order'])
  return {
    symbol: str(o, 'symbol', path),
    limitBandBps: nullableInt(o, 'limit_band_bps', path),
    asset: str(o, 'asset', path),
    assetScale: smallInt(o, 'asset_scale', path),
    maxOrderNotional: field(o, 'max_order_notional', path) === null
      ? null
      : decFromWire(str(o, 'max_order_notional', path), `${path}.max_order_notional`),
    maxOpenOrders: nullableInt(o, 'max_open_orders', path),
    defaultLeverage: smallInt(o, 'default_leverage', path),
    maxLeverage: smallInt(o, 'max_leverage', path),
    brackets: list(o, 'brackets', path).map((b, i) => bracket(b, `${path}.brackets[${i}]`)),
    ...(marketOrder === undefined ? {} : { marketOrder }),
  }
}

export function riskParamsFromWire(raw: unknown, path = 'riskParams'): RiskParams {
  const o = obj(raw, path)
  const limits = field(o, 'account_limits', path)
  const lp = `${path}.account_limits`
  let releaseId: bigint
  try {
    releaseId = parseFixed(str(o, 'release_id', path))
  } catch (e) {
    throw new Error(`${path}.release_id：${e instanceof Error ? e.message : String(e)}`, { cause: e })
  }
  return {
    releaseId,
    paramsHashPrefix: str(o, 'params_hash_prefix', path),
    accountLimits: limits === null ? null : { maxOpenOrders: smallInt(obj(limits, lp), 'max_open_orders', lp) },
    hardMaxOpenOrdersPerSide: smallInt(o, 'hard_max_open_orders_per_side', path),
    items: list(o, 'items', path).map((v, i) => item(v, `${path}.items[${i}]`)),
  }
}

/** symbol 省略返回全部可交易合约（按合约名升序）；给了只返回该合约一项，未知合约得 422/1004。 */
export async function getRiskParams(token: string, symbol?: string, signal?: AbortSignal): Promise<RiskParams> {
  const query = symbol === undefined ? '' : `?symbol=${encodeURIComponent(symbol)}`
  return riskParamsFromWire(await request('GET', `${V1}/risk-params${query}`, { token, signal }))
}
