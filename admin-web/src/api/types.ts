import type { AnalyticsStatusResponse, WhoamiResponse } from './generated/adminApi.ts'

// 最小类型，对着 services/admin/contracts/admin-openapi.json 的 StateResponse／GroupState／PendingIntent 手写。
// 十进制数一律是字符串（applied_seq、attempts、retry_after_ms 等），不经 Number。

export const ANALYTICS_TABLES = [
  'position_open', 'position_closed', 'position_daily', 'position_progress', 'position_instrument', 'position_revision',
] as const satisfies readonly (keyof AnalyticsStatusResponse['table_rows'])[]

// whoami 响应直接用 OpenAPI 生成的类型（features 为 {id, tier}[]，source 为枚举）。
// source 只用于展示，故放宽为 string：后端新增来源（如第②片的 iam）不应打断登录。
export type Whoami = Omit<WhoamiResponse, 'source'> & { source: string; step_up?: boolean }

export interface HaltState {
  platform: boolean
  count: string
  instruments: string[]
  overflow: boolean
  gen: string
  by?: string
  ref?: string
  at_ns?: string
  scope: string
}

export interface PausedState {
  pools: string
  instruments?: string[]
  more?: boolean
}

export type GroupStatus = 'ok' | 'unreachable'

export interface GroupState {
  group: string
  status: GroupStatus
  ready?: boolean
  state?: string
  reason?: string
  service_open?: boolean
  opened_by?: string
  applied_seq?: string
  journal_end?: string
  incarnation?: string
  group_seq?: string
  trading_halt?: HaltState
  liquidation_paused?: PausedState
}

export type IntentState = 'pending' | 'applied' | 'failed' | 'superseded' | 'cancelled'

export interface PendingIntent {
  intent_id: string
  group: string
  kind: string
  resource: string
  operator: string
  ref: string
  state: IntentState
  attempts: string
  last_error?: string
  next_attempt_at?: string
  created_at: string
  late?: string
}

export interface StateResponse {
  audit_degraded: boolean
  groups: GroupState[]
  pending: PendingIntent[]
}

// ---- 公共行情（docs/web-api/openapi.yaml 的 RestTicker／SymbolRow，只写本后台用到的字段）----
// 价量金额一律是字符串，不经 Number。`available` 为 false 时数值字段全部省略：不是 0。
export interface RestTicker {
  symbol: string
  available: boolean
  open?: string
  high?: string
  low?: string
  last?: string
  change?: string
  change_pct?: string
  volume?: string
  quote_volume?: string
  trade_count?: string
  bid_price?: string
  bid_qty?: string
  ask_price?: string
  ask_qty?: string
  window_start_ns?: string
  window_end_ns?: string
}

// 取值以外的写法按不可交易处理，所以这里放宽成 string。
export type TradingState = 'TRADING' | 'CLOSE_ONLY' | 'HALTED' | 'NOT_LISTED'

// 资产与精度扩展字段（base_asset 等）整份目录要么全有、要么全无，所以可选。
export interface SymbolRow {
  symbol: string
  // 合约号（整数）。线上字段名是 instrument（docs/api/openapi.yaml SymbolRow；合约表带合约号时才有，缺失不等于 0）：有就用来把持仓量汇总的合约号对到交易对，没有就「—」（见 docs/specs/admin-web.md 持仓量一节）。
  instrument?: number
  trading_state: string
  price_scale: number
  qty_scale: number
  tick_size: string
  step_size: string
  min_qty: string
  settle_asset?: string
  base_asset?: string
  quote_asset?: string
  quote_asset_scale?: number
}
