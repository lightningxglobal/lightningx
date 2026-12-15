import {rust} from './rust/http'
import * as views from './rust/views'
// 账户读口：GET /api/v1/balance、GET /api/v1/positions，以及私有 WS 的 account / positions 频道帧。
// 契约：docs/web-api/openapi.yaml（AccountHead、Balance、Risk、AssetBalance、Position、BalanceView、
// PositionsView、AccountFrameData）与 docs/web-api/websocket-private.md（account channel、positions channel）。
// 解析一律严格：必填键缺失、类型不对、封闭枚举出现未知值都抛错；契约写明「客户端应容忍」的开放集合
// （bucket、status、causes[].kind、mode）原样保留为字符串。金额不经过 number。
import { V1 } from '../apiPaths'
import { parseFixed, parseWireDecimal } from '../shared/format/fixed'
import { request } from './client'

/** 线上的十进制字符串：value 是去掉小数点后的缩放整数，scale 是线上的小数位数（定宽，显示时原样还原）。 */
export interface Dec {
  value: bigint
  scale: number
}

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
  // 金额若以 JSON number 出现，说明 JSON.parse 可能已经丢过精度——宁可拒收
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串，实际 ${typeof v}`)
  return v
}

function int64(o: Obj, key: string, path: string): bigint {
  try {
    return parseFixed(str(o, key, path))
  } catch (e) {
    throw new Error(`${path}.${key}：${e instanceof Error ? e.message : String(e)}`, { cause: e })
  }
}

function smallInt(o: Obj, key: string, path: string): number {
  const v = field(o, key, path)
  if (typeof v !== 'number' || !Number.isSafeInteger(v)) throw new Error(`${path}.${key} 应为整数`)
  return v
}

function bool(o: Obj, key: string, path: string): boolean {
  const v = field(o, key, path)
  if (typeof v !== 'boolean') throw new Error(`${path}.${key} 应为布尔值，实际 ${typeof v}`)
  return v
}

function list(o: Obj, key: string, path: string): unknown[] {
  const v = field(o, key, path)
  if (!Array.isArray(v)) throw new Error(`${path}.${key} 应为数组（空列表也要显式给出 []）`)
  return v
}

function enumName<T extends string>(o: Obj, key: string, path: string, allowed: readonly T[]): T {
  const v = str(o, key, path)
  const hit = allowed.find((a) => a === v)
  if (hit === undefined) throw new Error(`${path}.${key} 不是已知枚举名：${v}`)
  return hit
}

/** 严格解析一个线上十进制字符串，保留它的小数位数。where 只用于报错。 */
export function decFromWire(s: string, where: string): Dec {
  let value: bigint
  try {
    value = parseWireDecimal(s)
  } catch (e) {
    throw new Error(`${where}：${e instanceof Error ? e.message : String(e)}`, { cause: e })
  }
  const dot = s.indexOf('.')
  return { value, scale: dot < 0 ? 0 : s.length - dot - 1 }
}

function dec(o: Obj, key: string, path: string): Dec {
  return decFromWire(str(o, key, path), `${path}.${key}`)
}

/** 契约里「不出现」的可选金额：键不在就是 null；键在就必须是合法的十进制字符串。 */
function optDec(o: Obj, key: string, path: string): Dec | null {
  return Object.hasOwn(o, key) ? dec(o, key, path) : null
}

/** DecimalOrEmpty：没有标记价时是空字符串，解成 null（不是 0）。 */
function decOrEmpty(o: Obj, key: string, path: string): Dec | null {
  return str(o, key, path) === '' ? null : dec(o, key, path)
}

// ---- 类型 ----

export const RISK_STATES = ['unknown', 'no_exposure', 'healthy', 'liquidate'] as const
export type RiskState = (typeof RISK_STATES)[number]

/** 已命名的余额分桶。线上可能出现 `bucket_N`（未命名科目），契约要求当作未知科目忽略，所以字段类型是 string。 */
export const BALANCE_BUCKETS = [
  'trading_available', 'trading_reserved', 'trading_transfer_out',
  'funding_available', 'funding_restricted', 'funding_withdrawing', 'position_margin',
] as const
export type BalanceBucket = (typeof BALANCE_BUCKETS)[number]

/** 已知的保证金模式。契约要求容忍将来的 `mode_N`，所以字段类型是 string。 */
export const MARGIN_MODES = ['cross', 'isolated'] as const
export type MarginMode = (typeof MARGIN_MODES)[number]

export interface Cause {
  /** 开放集合（fill、cancel、cause_14…），不校验取值。 */
  kind: string
  id: bigint
}

/** 账户共同头部（AccountHead）。 */
export interface AccountHead {
  account: bigint
  incarnation: bigint
  acctSeq: bigint
  eventTimeNs: bigint
  /** 限制标志（no_trade / no_withdraw / no_deposit，将来可能有 bit_N），开放集合。 */
  status: string[]
  liquidating: boolean
  stale: boolean
  causes: Cause[]
}

export interface BalanceRow {
  asset: string
  assetId: number
  /** 见 BALANCE_BUCKETS；不在其中的值（bucket_N）按未知科目忽略。 */
  bucket: string
  amount: Dec
}

export interface RiskRow {
  asset: string
  assetId: number
  riskState: RiskState
  crossEquity: Dec
  debt: Dec
  crossMaintenance: Dec
  crossInitial: Dec
  crossUpl: Dec
  crossFunding: Dec
  free: Dec
  /** risk_state 为 unknown 或只有逐仓仓位时不出现。 */
  marginRatio: Dec | null
}

export interface AssetFunding {
  available: Dec
  restricted: Dec
  total: Dec
}

export interface AssetTrading {
  transferable?: Dec
  walletBalance: Dec
  reserved: Dec
  positionMargin: Dec
  frozen: Dec
  available: Dec
  debt: Dec
  riskState: RiskState
  /** 以下各项缺标记价等情况下「不出现」，不是 0。 */
  crossUsed: Dec | null
  unrealizedPnl: Dec | null
  fundingAccrued: Dec | null
  marginBalance: Dec | null
  crossMarginRatio: Dec | null
}

export interface AssetBalance {
  asset: string
  assetId: number
  funding: AssetFunding
  trading: AssetTrading
  total: Dec
  /** trading.marginBalance 不出现时不出现。 */
  equity: Dec | null
}

export interface BalanceView extends AccountHead {
  balances: BalanceRow[]
  risk: RiskRow[]
  assets: AssetBalance[]
}

/** account 频道帧的 data：估值出错时推送照发，但不带 risk 与 assets（此时为 null）。 */
export interface AccountFrameView extends AccountHead {
  balances: BalanceRow[]
  risk: RiskRow[] | null
  assets: AssetBalance[] | null
}

export interface Position {
  symbol: string
  instrumentId: number
  settleAsset: string
  /** 见 MARGIN_MODES；开放集合。 */
  mode: string
  leverage: number
  /** 带符号：正为多、负为空；无持仓的行是零值。 */
  net: Dec
  cost: Dec
  realized: Dec
  isolatedMargin: Dec
  /** 以下六项线上为空字符串（没有标记价）时是 null，不要当作 0。 */
  mark: Dec | null
  markUpl: Dec | null
  funding: Dec | null
  maintenance: Dec | null
  initial: Dec | null
  equity: Dec | null
  riskState: RiskState
  /** 没有、未知或仓位为零时不出现。 */
  liquidationPrice: Dec | null
  /** net 为 0 等情况下不出现。 */
  entryPrice: Dec | null
}

export interface PositionsView extends AccountHead {
  positions: Position[]
}

/** 每一帧都是完整视图，直接替换本地状态；只丢弃 acctSeq 更旧的帧（相同的是标记价刷新，要收）。 */
export type AccountFrameType = 'snapshot' | 'update' | 'resync'

export interface AccountFrame {
  kind: AccountFrameType
  seq: bigint
  view: AccountFrameView
}

export interface PositionsFrame {
  kind: AccountFrameType
  seq: bigint
  view: PositionsView
}

// ---- 解码 ----

function headFromWire(o: Obj, path: string): AccountHead {
  return {
    account: int64(o, 'account', path),
    incarnation: int64(o, 'incarnation', path),
    acctSeq: int64(o, 'acct_seq', path),
    eventTimeNs: int64(o, 'event_time_ns', path),
    status: list(o, 'status', path).map((v, i) => {
      if (typeof v !== 'string') throw new Error(`${path}.status[${i}] 应为字符串，实际 ${typeof v}`)
      return v
    }),
    liquidating: bool(o, 'liquidating', path),
    stale: bool(o, 'stale', path),
    causes: list(o, 'causes', path).map((v, i) => {
      const p = `${path}.causes[${i}]`
      const c = obj(v, p)
      return { kind: str(c, 'kind', p), id: int64(c, 'id', p) }
    }),
  }
}

function balanceRow(v: unknown, path: string): BalanceRow {
  const o = obj(v, path)
  return {
    asset: str(o, 'asset', path),
    assetId: smallInt(o, 'asset_id', path),
    bucket: str(o, 'bucket', path),
    amount: dec(o, 'amount', path),
  }
}

function riskRow(v: unknown, path: string): RiskRow {
  const o = obj(v, path)
  return {
    asset: str(o, 'asset', path),
    assetId: smallInt(o, 'asset_id', path),
    riskState: enumName(o, 'risk_state', path, RISK_STATES),
    crossEquity: dec(o, 'cross_equity', path),
    debt: dec(o, 'debt', path),
    crossMaintenance: dec(o, 'cross_maintenance', path),
    crossInitial: dec(o, 'cross_initial', path),
    crossUpl: dec(o, 'cross_upl', path),
    crossFunding: dec(o, 'cross_funding', path),
    free: dec(o, 'free', path),
    marginRatio: optDec(o, 'margin_ratio', path),
  }
}

function assetBalance(v: unknown, path: string): AssetBalance {
  const o = obj(v, path)
  const fp = `${path}.funding`
  const f = obj(field(o, 'funding', path), fp)
  const tp = `${path}.trading`
  const t = obj(field(o, 'trading', path), tp)
  return {
    asset: str(o, 'asset', path),
    assetId: smallInt(o, 'asset_id', path),
    funding: { available: dec(f, 'available', fp), restricted: dec(f, 'restricted', fp), total: dec(f, 'total', fp) },
    trading: {
      walletBalance: dec(t, 'wallet_balance', tp),
      reserved: dec(t, 'reserved', tp),
      positionMargin: dec(t, 'position_margin', tp),
      frozen: dec(t, 'frozen', tp),
      available: dec(t, 'available', tp),
      debt: dec(t, 'debt', tp),
      riskState: enumName(t, 'risk_state', tp, RISK_STATES),
      crossUsed: optDec(t, 'cross_used', tp),
      unrealizedPnl: optDec(t, 'unrealized_pnl', tp),
      fundingAccrued: optDec(t, 'funding_accrued', tp),
      marginBalance: optDec(t, 'margin_balance', tp),
      crossMarginRatio: optDec(t, 'cross_margin_ratio', tp),
    },
    total: dec(o, 'total', path),
    equity: optDec(o, 'equity', path),
  }
}

function position(v: unknown, path: string): Position {
  const o = obj(v, path)
  return {
    symbol: str(o, 'symbol', path),
    instrumentId: smallInt(o, 'instrument_id', path),
    settleAsset: str(o, 'settle_asset', path),
    mode: str(o, 'mode', path),
    leverage: smallInt(o, 'leverage', path),
    net: dec(o, 'net', path),
    cost: dec(o, 'cost', path),
    realized: dec(o, 'realized', path),
    isolatedMargin: dec(o, 'isolated_margin', path),
    mark: decOrEmpty(o, 'mark', path),
    markUpl: decOrEmpty(o, 'mark_upl', path),
    funding: decOrEmpty(o, 'funding', path),
    maintenance: decOrEmpty(o, 'maintenance', path),
    initial: decOrEmpty(o, 'initial', path),
    equity: decOrEmpty(o, 'equity', path),
    riskState: enumName(o, 'risk_state', path, RISK_STATES),
    liquidationPrice: optDec(o, 'liquidation_price', path),
    entryPrice: optDec(o, 'entry_price', path),
  }
}

const rows = <T>(o: Obj, key: string, path: string, one: (v: unknown, p: string) => T): T[] =>
  list(o, key, path).map((v, i) => one(v, `${path}.${key}[${i}]`))

export function balanceFromWire(raw: unknown, path = 'balance'): BalanceView {
  const o = obj(raw, path)
  return {
    ...headFromWire(o, path),
    balances: rows(o, 'balances', path, balanceRow),
    risk: rows(o, 'risk', path, riskRow),
    assets: rows(o, 'assets', path, assetBalance),
  }
}

export function positionsFromWire(raw: unknown, path = 'positions'): PositionsView {
  const o = obj(raw, path)
  return { ...headFromWire(o, path), positions: rows(o, 'positions', path, position) }
}

function accountFrameView(raw: unknown, path: string): AccountFrameView {
  const o = obj(raw, path)
  return {
    ...headFromWire(o, path),
    balances: rows(o, 'balances', path, balanceRow),
    risk: Object.hasOwn(o, 'risk') ? rows(o, 'risk', path, riskRow) : null,
    assets: Object.hasOwn(o, 'assets') ? rows(o, 'assets', path, assetBalance) : null,
  }
}

const FRAME_TYPES: readonly AccountFrameType[] = ['snapshot', 'update', 'resync']

/** 不是该频道的数据帧（别的频道、subscribed 回执、error 帧、将来的新帧类型）返回 null，交给 wsFrameFromWire。 */
function dataFrame<V>(raw: unknown, channel: string, view: (v: unknown, p: string) => V):
  { kind: AccountFrameType; seq: bigint; view: V } | null {
  const o = obj(raw, 'frame')
  if (o['channel'] !== channel) return null
  const kind = FRAME_TYPES.find((t) => t === o['type'])
  if (kind === undefined) return null
  return { kind, seq: int64(o, 'seq', 'frame'), view: view(field(o, 'data', 'frame'), 'frame.data') }
}

export function accountFrameFromWire(raw: unknown): AccountFrame | null {
  return dataFrame(raw, 'account', accountFrameView)
}

export function positionsFrameFromWire(raw: unknown): PositionsFrame | null {
  return dataFrame(raw, 'positions', positionsFromWire)
}

// ---- 读取 ----

/** min：读后写下界（写操作应答的 acct_seq 与当前视图的 incarnation）；到不了时服务端回当前视图并置 stale。 */
export async function getBalance(token: string, min?: { acctSeq: bigint; incarnation: bigint }): Promise<BalanceView> {
  if(rust) return views.accountBalance(token)
  const q = min === undefined ? '' : `?min_acct_seq=${min.acctSeq.toString()}&min_acct_incarnation=${min.incarnation.toString()}`
  return balanceFromWire(await request('GET', `${V1}/balance${q}`, { token }))
}

/** 账户视图的新旧（websocket-private「account」）：代号大者新；同代号看 acct_seq，相同 acct_seq 是标记价刷新，不算更旧。 */
export function isOlderView(a: { incarnation: bigint; acctSeq: bigint }, than: { incarnation: bigint; acctSeq: bigint }): boolean {
  return a.incarnation < than.incarnation || (a.incarnation === than.incarnation && a.acctSeq < than.acctSeq)
}

export async function getPositions(token: string, signal?: AbortSignal): Promise<PositionsView> {
  if(rust) return views.positions(token,signal)
  return positionsFromWire(await request('GET', `${V1}/positions`, { token, signal }))
}
