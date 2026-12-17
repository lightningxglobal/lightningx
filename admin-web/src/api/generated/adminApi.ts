// 由 scripts/gen-api-types.mjs 从 services/admin/contracts/admin-openapi.json 生成，不要手改（npm run check 会比对）。
// 十进制数（attempts、retry_after_ms、金额、价格、序号）一律是字符串，不转 number。

export const API_VERSION = '1'

// 枚举取值表，键为「Schema.字段」。前端不手写这些取值。
export const ENUM_VALUES = {
  'Error.reason': ['audit_degraded', 'idempotency_full', 'internal', 'unavailable', 'unknown_group', 'freeze_failed', 'unfreeze_failed', 'provision_failed', 'subsystem_unknown', 'force_close_unknown', 'tier_unknown', 'catalog_unknown', 'catalog_retirement_pending', 'all_unreachable', 'mark_override_not_configured', 'self_change', 'name_taken', 'exclusion_violation', 'last_super_admin', 'last_halt_holder', 'file_managed', 'sources_required', 'sources_invalid'],
  'GroupResult.outcome': ['applied', 'pending', 'failed', 'superseded', 'cancelled'],
  'ServiceCloseRequest.confirm': ['CLOSE-SERVICE'],
  'StatusRequest.flags': ['no-trade', 'no-withdraw', 'no-deposit'],
  'CancelResponse.state': ['cancelled'],
  'Health.status': ['ok'],
  'TradingHaltRequest.scope': ['instrument', 'all'],
  'TradingHaltRequest.confirm': ['HALT-ALL'],
  'TradingResumeRequest.scope': ['instrument', 'all'],
  'TradingResumeRequest.confirm': ['LOOSEN-HALT'],
  'AnalyticsStatusResponse.registration_state': ['registered', 'awaiting', 'lost', 'unregistered'],
  'AnalyticsStatusResponse.state': ['healthy', 'degraded', 'unavailable'],
  'AnalyticsStatusSource.state': ['healthy', 'degraded', 'unavailable'],
  'WhoamiResponse.features.tier': ['none', 'read', 'write'],
  'WhoamiResponse.source': ['file'],
  'AdjustRequest.bucket': ['trading', 'funding'],
  'DispositionRequest.tier': ['observe', 'reduce-only', 'freeze-withdraw', 'full-freeze'],
  'GroupState.status': ['ok', 'unreachable'],
  'PendingIntent.state': ['pending', 'applied', 'failed', 'superseded', 'cancelled'],
  'IntentItem.state': ['pending', 'applied', 'failed', 'superseded', 'cancelled'],
  'FundAsset.status': ['ok', 'unknown', 'overflow'],
  'FundGroup.status': ['ok', 'unreachable', 'not_configured'],
  'ReconcileAccount.status': ['ok', 'unreachable', 'not_configured', 'unknown_group'],
  'ReconcileAccount.differences': ['frozen_identity_account_not_stopped', 'flags_differ_from_last_request'],
  'SystemAccountOpenRequest.kind': ['internal', 'insurance_fund', 'system'],
  'CloseFundsRequestResponse.state': ['closed_not_applied'],
  'IamAdmin.source': ['file', 'iam'],
  'IamAdmin.status': ['enabled', 'disabled'],
  'IamRoleFeature.tier': ['read', 'write'],
  'IamRole.kind': ['builtin', 'custom'],
  'IamRole.status': ['active'],
  'SubsystemControlResponse.action': ['pause', 'resume'],
  'SubsystemControlResponse.result': ['ok', 'not_supported'],
  'SubsystemControlResponse.state': ['paused', 'running', 'not_supported'],
  'SubsystemItem.state': ['running', 'paused', 'unknown', 'unsupported_replicated', 'readonly'],
  'SubsystemRegistration.state': ['registered', 'awaiting', 'lost', 'unregistered'],
  'SubsystemRegistrationMember.state': ['registered', 'awaiting', 'lost'],
  'SubsystemHealth.status': ['ok', 'degraded', 'down', 'unknown'],
  'SubsystemHealth.probe_error': ['unreachable', 'timeout', 'bad_response', 'unauthorized', 'not_supported'],
  'PositionCloseResponse.result': ['applied', 'not_supported'],
  'AccountPositionsResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'ReadListResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'AccountReadResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'TierWriteResponse.result': ['applied', 'not_supported'],
  'AccountTierResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'AccountTierResponse.assignment_status': ['confirmed', 'default_zero'],
  'OpenInterestResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'OpenInterestResponse.groups.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'InstrumentAssetsResponse.status': ['ok', 'not_configured', 'unavailable', 'not_supported'],
  'InstrumentAssetRegisterResponse.result': ['applied', 'not_supported'],
  'InstrumentBootstrapRequest.instruments.product': ['PERPETUAL', 'FUTURE'],
  'InstrumentBootstrapRequest.instruments.payoff': ['LINEAR', 'INVERSE'],
  'InstrumentBootstrapRequest.instruments.qty_unit': ['BASE_ASSET', 'CONTRACT'],
  'InstrumentWriteResponse.result': ['applied', 'not_supported'],
  'InstrumentWriteResponse.finalization': ['pending', 'complete'],
  'InstrumentCatalogItem.product': ['PERPETUAL', 'FUTURE'],
  'InstrumentCatalogItem.status': ['registered', 'listed', 'delisting', 'delisted'],
  'InstrumentCatalogItem.trading_mode': ['OPEN', 'HALTED', 'CLOSE_ONLY'],
  'InstrumentsResponse.status': ['ok', 'unavailable', 'not_supported', 'unauthorized', 'unknown', 'not_configured'],
  'InstrumentEndpointResult.outcome': ['adopted', 'skipped'],
  'InstrumentEndpoint.role': ['authority', 'follower'],
  'InstrumentEndpoint.state': ['current', 'behind', 'staged', 'lost', 'unknown'],
  'InstrumentEndpointsResponse.status': ['ok', 'not_configured'],
  'InstrumentEndpointAcksResponse.status': ['ok', 'not_configured', 'unknown'],
  'InstrumentAdjudicateRequest.action': ['handled', 'false_alarm'],
  'InstrumentAdjudicateRequest.confirm': ['ADJUDICATE-REGRESSION'],
  'InstrumentRegression.kind': ['higher_release', 'same_release_other_hash'],
  'InstrumentActionResponse.action': ['resend', 'resync', 'clear_staged', 'resubmit', 'deregister', 'adjudicate'],
  'InstrumentActionResponse.result': ['applied'],
  'InstrumentActionResponse.adjudication': ['handled', 'false_alarm'],
  'MatcherAddResponse.action': ['matcher_add'],
  'MatcherAddResponse.result': ['applied'],
  'MatcherInstrumentsResponse.members.result': ['added', 'genesis', 'bad_id', 'owned_elsewhere', 'capacity_full', 'result_evicted', 'none'],
} as const

export type ErrorReason = (typeof ENUM_VALUES)['Error.reason'][number]
export type GroupOutcome = (typeof ENUM_VALUES)['GroupResult.outcome'][number]
export type IntentState = (typeof ENUM_VALUES)['PendingIntent.state'][number]

export interface ApiErrorBody {
  err_code: number
  err_msg: string
  retry: string
  retry_after_ms: string
  request_id: string
  reason?: 'audit_degraded' | 'idempotency_full' | 'internal' | 'unavailable' | 'unknown_group' | 'freeze_failed' | 'unfreeze_failed' | 'provision_failed' | 'subsystem_unknown' | 'force_close_unknown' | 'tier_unknown' | 'catalog_unknown' | 'catalog_retirement_pending' | 'all_unreachable' | 'mark_override_not_configured' | 'self_change' | 'name_taken' | 'exclusion_violation' | 'last_super_admin' | 'last_halt_holder' | 'file_managed' | 'sources_required' | 'sources_invalid'
  data?: Record<string, unknown>[]
}

export interface GroupResult {
  group: string
  intent_id: string
  outcome: 'applied' | 'pending' | 'failed' | 'superseded' | 'cancelled'
  reason?: string
  attempts: string
  elapsed_ms: string
}

export interface WriteResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  audit_degraded: boolean
  results: GroupResult[]
}

export interface ServiceOpenRequest {
  ref: string
  reason: string
  group: string
}

export interface ServiceCloseRequest {
  ref: string
  reason: string
  group: string
  confirm: 'CLOSE-SERVICE'
}

export interface StatusRequest {
  ref: string
  reason: string
  group: string
  flags: ('no-trade' | 'no-withdraw' | 'no-deposit')[]
  version: string
}

export interface MarkRequest {
  ref: string
  reason: string
  group: string
  symbol: string
  price: string
  version?: string
}

export interface CancelRequest {
  ref: string
  reason: string
}

export interface CancelResponse {
  intent_id: string
  state: 'cancelled'
  in_flight: boolean
}

export interface StateResponse {
  audit_degraded: boolean
  groups: GroupState[]
  pending: PendingIntent[]
}

export interface Health {
  status: 'ok'
}

export interface TradingHaltRequest {
  ref: string
  reason: string
  group: string
  scope: 'instrument' | 'all'
  instrument?: string
  confirm?: 'HALT-ALL'
}

export interface TradingResumeRequest {
  ref: string
  reason: string
  group: string
  scope: 'instrument' | 'all'
  instrument?: string
  to_close_only?: boolean
  confirm?: 'LOOSEN-HALT'
}

export interface TradingCloseOnlyRequest {
  ref: string
  reason: string
  group: string
  instrument: string
}

export interface SettlementPriceRequest {
  ref: string
  reason: string
  group: string
  symbol: string
  price: string
}

export interface FinancialReconciliationCheck {
  check: string
  status: string
  reason: string
}

export interface FinancialReconciliationFunds {
  status: string
  reason?: string
  baseline_seq?: string
  projection_seq?: string
  baseline_incarnation?: string
  projection_incarnation?: string
  verify_from?: string
  checks?: FinancialReconciliationCheck[]
  comparable: boolean
  totals?: FinancialReconciliationAsset[]
}

export interface FinancialPositionTotal {
  instrument: string
  net: string
  nonzero_accounts: string
}

export interface FinancialReconciliationPositions {
  status: string
  reason?: string
  incarnation?: string
  group_seq?: string
  snapshot_sha256?: string
  accounts: string
  instruments?: FinancialPositionTotal[]
}

export interface FinancialReconciliationGroup {
  group: string
  funds: FinancialReconciliationFunds
  positions: FinancialReconciliationPositions
}

export interface FinancialReconciliationDelta {
  rows: string
  net: string
  absolute: string
}

export interface FinancialReconciliationAsset {
  asset: string
  accounts: string
  keys: string
  confirmed: FinancialReconciliationDelta
  observed: FinancialReconciliationDelta
  code?: string
  scale?: string
}

export interface AnalyticsStatusResponse {
  reachable: boolean
  registration_state: 'registered' | 'awaiting' | 'lost' | 'unregistered'
  member: string
  checked_at: string
  state: 'healthy' | 'degraded' | 'unavailable'
  reasons: string[]
  has_rebuilding: boolean
  rebuilding: boolean
  started_at: string
  build: string
  sources: AnalyticsStatusSource[]
  table_rows: { position_open: string; position_closed: string; position_daily: string; position_progress: string; position_instrument: string; position_revision: string }
}

export interface AnalyticsStatusSource {
  group: string
  state: 'healthy' | 'degraded' | 'unavailable'
  incarnation: string
  checkpoint_seq: string
  rebuild_target_incarnation: string
  rebuild_target_seq: string
  ledger_head_seq: string
  lag_seq: string
  checkpoint_event_time: string
  lag_seconds: string
  last_batch_at: string
  last_error: { present: boolean; reason: string; at: string }
  fee_cut: string
  coverage_from: string
  history_reset: { present: boolean; at: string; old_open_segments: string }
}

export interface FinancialReconciliationResponse {
  status: string
  latest: { id: string; started_at: string; finished_at: string; funds_status: string; positions_status: string; positions_by_account_status: string; complete: boolean; funds_checked_groups: string; positions_checked_groups: string; groups: FinancialReconciliationGroup[]; fund_totals: FinancialReconciliationAsset[]; position_totals: FinancialPositionTotal[]; fund_totals_reason?: string; total_differences: string; retained_differences: string } | null
  last_complete: { id: string; started_at: string; finished_at: string; funds_status: string; positions_status: string; positions_by_account_status: string; complete: boolean; funds_checked_groups: string; positions_checked_groups: string; groups: FinancialReconciliationGroup[]; fund_totals: FinancialReconciliationAsset[]; position_totals: FinancialPositionTotal[]; fund_totals_reason?: string; total_differences: string; retained_differences: string } | null
}

export interface FinancialDifference {
  group: string
  account: string
  asset: string
  status: string
  baseline: string
  projection: string
  delta: string
  bucket: string
  check: string
}

export interface FinancialReconciliationDifferences {
  report: string
  rows: FinancialDifference[]
  next?: string
}

export interface RiskFundResponse {
  groups: FundGroup[]
}

export interface WhoamiResponse {
  operator: string
  roles: string[]
  permissions: string[]
  features: { id: string; tier: 'none' | 'read' | 'write' }[]
  source_restricted: boolean
  source: 'file'
}

export interface AdjustRequest {
  ref: string
  reason: string
  group: string
  account: string
  asset: string
  bucket: 'trading' | 'funding'
  amount: string
}

export interface InsuranceAdjustRequest {
  ref: string
  reason: string
  group: string
  asset: string
  amount: string
}

export interface DispositionRequest {
  ref: string
  reason: string
  group: string
  version?: string
  tier?: 'observe' | 'reduce-only' | 'freeze-withdraw' | 'full-freeze'
}

export interface LiquidationRetryRequest {
  ref: string
  reason: string
  group: string
  instrument: string
}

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

export interface GroupState {
  group: string
  status: 'ok' | 'unreachable'
  ready?: boolean
  state?: string
  reason?: string
  service_open?: boolean
  opened_by?: string
  applied_seq?: string
  journal_end?: string
  incarnation?: string
  group_seq?: string
  lanes?: Record<string, string>
  lane_counters?: Record<string, Record<string, string>>
  trading_halt?: HaltState
  liquidation_paused?: PausedState
}

export interface PendingIntent {
  intent_id: string
  group: string
  kind: string
  resource: string
  operator: string
  ref: string
  state: 'pending' | 'applied' | 'failed' | 'superseded' | 'cancelled'
  attempts: string
  last_error?: string
  next_attempt_at?: string
  created_at: string
  late?: string
}

export interface AuditRecordItem {
  at: string
  business: string
  action: string
  operator: string
  target: string
  ref: string
  reason: string
  result: string
  high_risk: boolean
  intent_id: string
  derived_request_id: string
}

export interface AuditRecordsResponse {
  audit_degraded: boolean
  items: AuditRecordItem[]
  next_cursor: string
  has_more: boolean
  truncated: boolean
}

export interface MyHistoryItem {
  at: string
  business: string
  action: string
  target: string
  ref: string
  reason: string
  result: string
  high_risk: boolean
  intent_id: string
  derived_request_id: string
}

export interface MyHistoryResponse {
  audit_degraded: boolean
  items: MyHistoryItem[]
  next_cursor: string
  has_more: boolean
  truncated: boolean
}

export interface IntentItem {
  intent_id: string
  derived_request_id: string
  group: string
  kind: string
  resource: string
  operator: string
  permission: string
  state: 'pending' | 'applied' | 'failed' | 'superseded' | 'cancelled'
  attempts: string
  last_error: string
  uncertain: boolean
  created_at: string
  final_at: string
  late: string
  ref: string
  reason: string
  source: string
}

export interface IntentsResponse {
  audit_degraded: boolean
  items: IntentItem[]
  next_cursor: string
}

export interface FundAsset {
  asset: string
  scale: number
  status: 'ok' | 'unknown' | 'overflow'
  equity?: string
}

export interface FundGroup {
  group: string
  status: 'ok' | 'unreachable' | 'not_configured'
  as_of_seq?: string
  assets?: FundAsset[]
}

export interface ReconcileAccount {
  account: string
  group: string
  status: 'ok' | 'unreachable' | 'not_configured' | 'unknown_group'
  flags?: string[]
  version?: string
  requested?: string[]
  pending: string
  differences?: ('frozen_identity_account_not_stopped' | 'flags_differ_from_last_request')[]
}

export interface ReconcileResponse {
  user: string
  frozen: boolean
  consistent: boolean
  accounts: ReconcileAccount[]
}

export interface FreezeUserRequest {
  ref: string
  reason: string
}

export interface SystemAccountOpenRequest {
  ref: string
  reason: string
  kind: 'internal' | 'insurance_fund' | 'system'
  purpose: string
  risk_group: number
  label: string
}

export interface SystemAccountResult {
  account_group_id: string
  account_id: string
  risk_group: string
  kind: string
  purpose: string
  label: string
}

export interface UnfreezeUserResponse {
  user: string
  frozen: boolean
  ref: string
}

export interface UnfreezeUserRequest {
  ref: string
  reason: string
}

export interface ReleaseRestrictedRequest {
  ref: string
  reason: string
  group: string
  account: string
  asset: string
  amount: string
}

export interface CloseFundsRequestRequest {
  ref: string
  reason: string
  group: string
  request_id: string
  account?: string
}

export interface CloseFundsRequestResponse {
  group: string
  request_id: string
  state: 'closed_not_applied'
  ref: string
}

export interface IamCreateRequest {
  ref: string
  reason: string
  name: string
  roles: string[]
  allowed_sources: string[]
  note?: string
}

export interface IamUpdateRequest {
  ref: string
  reason: string
  roles?: string[]
  allowed_sources?: string[]
  reset_password?: boolean
}

export interface IamToggleRequest {
  ref: string
  reason: string
}

export interface IamAdmin {
  name: string
  source: 'file' | 'iam'
  roles: string[]
  allowed_sources: string[]
  status: 'enabled' | 'disabled'
  created_at: string
  last_active_at: string
  note: string
}

export interface IamAdminsResponse {
  items: IamAdmin[]
}

export interface IamWriteResponse {
  replayed: boolean
  ref: string
  audit_degraded: boolean
  high_risk: boolean
  token_issued: boolean
  token_shown_before: boolean
  token?: string
  admin: IamAdmin
  password?: string
  password_issued?: boolean
  password_shown_before?: boolean
}

export interface IamCatalogResponse {
  features: { id?: string; group?: string; read?: string[]; write?: string[]; read_only?: boolean; write_only?: boolean; reserved?: boolean; compiled_only?: boolean }[]
  conflict_pairs: { left?: string[]; right?: string[] }[]
  compiled_roles: { name?: string; permissions?: string[] }[]
}

export interface IamRoleFeature {
  id: string
  tier: 'read' | 'write'
}

export interface IamRole {
  name: string
  kind: 'builtin' | 'custom'
  status: 'active'
  features: IamRoleFeature[]
  permissions: string[]
  user_count: string
  created_at: string
}

export interface IamRolesResponse {
  items: IamRole[]
}

export interface IamRoleCreateRequest {
  ref: string
  reason: string
  name: string
  features: IamRoleFeature[]
}

export interface IamRoleUpdateRequest {
  ref: string
  reason: string
  name?: string
  features: IamRoleFeature[]
}

export interface IamRoleWriteResponse {
  replayed: boolean
  ref: string
  audit_degraded: boolean
  high_risk: boolean
  token_issued: boolean
  token_shown_before: boolean
  role: IamRole
}

export interface SubsystemControlRequest {
  ref: string
  reason: string
}

export interface SubsystemControlResponse {
  id: string
  action: 'pause' | 'resume'
  result: 'ok' | 'not_supported'
  state: 'paused' | 'running' | 'not_supported'
  message?: string
  ref: string
  derived_request_id: string
  replayed: boolean
}

export interface SubsystemItem {
  id: string
  name: string
  configured: boolean
  state: 'running' | 'paused' | 'unknown' | 'unsupported_replicated' | 'readonly'
  last?: { action: 'pause' | 'resume'; result: 'ok' | 'not_supported' | 'unknown' | 'unauthorized'; at: string; operator: string }
  readonly?: boolean
  health?: SubsystemHealth
  registration?: SubsystemRegistration
}

export interface SubsystemRegistration {
  state: 'registered' | 'awaiting' | 'lost' | 'unregistered'
  members: SubsystemRegistrationMember[]
}

export interface SubsystemRegistrationMember {
  member: string
  state: 'registered' | 'awaiting' | 'lost'
  health_base: string
  first_registered_at: string
  last_registered_at: string
}

export interface SubsystemsResponse {
  subsystems: SubsystemItem[]
}

export interface SubsystemHealth {
  status: 'ok' | 'degraded' | 'down' | 'unknown'
  since?: string
  reasons: string[]
  details?: Record<string, string>
  details_truncated?: boolean
  probe_error?: 'unreachable' | 'timeout' | 'bad_response' | 'unauthorized' | 'not_supported'
  checked_at: string
  site?: string
  source?: string
  members?: Record<string, unknown>[]
}

export interface PositionCloseRequest {
  ref: string
  reason: string
  group: string
  instrument: string
  qty: string
}

export interface PositionCloseOutcome {
  filled_qty: string
  remaining_qty: string
  avg_price: string
  realized_pnl: string
}

export interface PositionCloseResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  applied: boolean
  result: 'applied' | 'not_supported'
  message?: string
  outcome?: PositionCloseOutcome
}

export interface AccountPositionRow {
  instrument: string
  qty: string
  cost_basis: string
  mark_price: string
  mark_age_ms: string
  unrealized_pnl: string
  maintenance_margin: string
  liquidating: boolean
}

export interface AccountPositionsResponse {
  group: string
  account: string
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  as_of?: string
  source?: string
  follower?: boolean
  unavailable?: string
  positions?: AccountPositionRow[]
}

export interface ReadListResponse {
  group?: string
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  as_of?: string
  source?: string
  follower?: boolean
  unavailable?: string
  limit_max?: string
  truncated?: boolean
  next_cursor?: string
  items?: Record<string, unknown>[]
}

export interface AccountReadResponse {
  account: string
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  as_of?: string
  source?: string
  unavailable?: string
  user_id?: string
  group?: string
  kind?: string
  account_status?: string
  balances?: Record<string, unknown>[]
}

export interface TierPinRequest {
  ref: string
  reason: string
  tier: string
}

export interface TierUnpinRequest {
  ref: string
  reason: string
}

export interface TierWriteResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  applied: boolean
  result: 'applied' | 'not_supported'
  message?: string
  tier?: string
  pinned?: boolean
}

export interface AccountTierResponse {
  account: string
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  as_of?: string
  source?: string
  unavailable?: string
  tier?: string
  assignment_status?: 'confirmed' | 'default_zero'
  computed_tier?: string
  rules_version?: string
  pinned?: boolean
  pin?: { operator?: string; reason?: string; at?: string } | null
}

export interface OpenInterestResponse {
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  groups: { group: string; status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'; as_of?: string; source?: string; follower?: boolean; unavailable?: string; items?: { instrument: string; long: string; short: string; scale: string; accounts: string }[] }[]
  totals: { instrument: string; long?: string; short?: string; scale?: string; groups: string; scale_mismatch?: boolean }[]
  partial: boolean
  as_of?: string
}

export interface InstrumentAsset {
  id: string
  code: string
  amount_scale: string
}

export interface InstrumentAssetsResponse {
  status: 'ok' | 'not_configured' | 'unavailable' | 'not_supported'
  items?: InstrumentAsset[]
}

export interface InstrumentAssetRegisterRequest {
  ref: string
  reason: string
  code: string
  amount_scale: number
}

export interface InstrumentAssetRegisterResponse {
  result: 'applied' | 'not_supported'
  applied: boolean
  replayed: boolean
  derived_request_id: string
  ref: string
  asset?: InstrumentAsset
}

export interface InstrumentRegisterRequest {
  ref: string
  reason: string
  instrument: { symbol: string; product: 'PERPETUAL' | 'FUTURE'; payoff: 'LINEAR' | 'INVERSE'; base_asset: string; quote_asset: string; settle_asset: string; price_scale: number; qty_scale: number; qty_unit: 'BASE_ASSET' | 'CONTRACT'; tick_size: string; step_size: string; min_qty: string; max_qty_limit: string; max_qty_market: string; contract_size?: string; matcher_instance: number }
}

export interface InstrumentBootstrapRequest {
  account_limits: { max_open_orders: number; reduce_only_sweep_keys: number }
  ref: string
  reason: string
  assets: { id: number; code: string; amount_scale: number }[]
  instruments: { instrument_id: number; symbol: string; product: 'PERPETUAL' | 'FUTURE'; payoff: 'LINEAR' | 'INVERSE'; base_asset: string; quote_asset: string; settle_asset: string; price_scale: number; qty_scale: number; qty_unit: 'BASE_ASSET' | 'CONTRACT'; tick_size: string; step_size: string; min_qty: string; max_qty_limit: string; max_qty_market: string; contract_size?: string; matcher_instance: number }[]
}

export interface InstrumentDelistRequest {
  ref: string
  reason: string
  mode: string
}

export interface InstrumentRiskSection {
  brackets: { max_notional: string; im_bps: number; mm_bps: number }[]
  maker_fee_bps: number
  taker_fee_bps: number
  protection_band_bps: number
  liquidation_fee_bps: number
  limit_band_bps: number
  max_open_orders: number
  max_order_notional?: string
  funding?: InstrumentFundingSection
}

export interface InstrumentFundingSection {
  interval_ms: number
  interest: number
  clamp_band: number
  impact_margin_notional: string
}

export interface InstrumentListRequest {
  risk: InstrumentRiskSection
  ref: string
  reason: string
}

export interface InstrumentWriteResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  applied: boolean
  result: 'applied' | 'not_supported'
  message?: string
  release_id?: string
  content_hash?: string
  published?: boolean
  finalization?: 'pending' | 'complete'
  adopted_by?: unknown[]
}

export interface InstrumentCatalogItem {
  symbol: string
  product: 'PERPETUAL' | 'FUTURE'
  status: 'registered' | 'listed' | 'delisting' | 'delisted'
  trading_mode: 'OPEN' | 'HALTED' | 'CLOSE_ONLY'
  matcher_instance: number
  base: string
  quote: string
  tick: string
  step: string
  revision: string
  price_scale: number
  qty_scale: number
  min_price: string
  max_price: string
  limit_tifs: number
  market_tifs: number
  limit?: InstrumentCatalogQuantity
  market?: InstrumentCatalogQuantity
  risk?: InstrumentCatalogRisk
}

export interface InstrumentCatalogQuantity {
  step: string
  min: string
  max: string
}

export interface InstrumentCatalogRisk {
  brackets: { max_notional: string; im_bps: number; mm_bps: number }[]
  maker_fee_bps: number
  taker_fee_bps: number
  protection_band_bps: number
  liquidation_fee_bps: number
  limit_band_bps: number
  max_open_orders: number
  max_order_notional?: string
  funding?: InstrumentFundingSection
  market_ioc_enabled?: boolean
  liquidation_feed_enabled?: boolean
}

export interface InstrumentsResponse {
  status: 'ok' | 'unavailable' | 'not_supported' | 'unauthorized' | 'unknown' | 'not_configured'
  release_id?: string
  content_hash?: string
  published_at?: string
  as_of?: string
  source?: string
  limit_max?: string
  truncated?: boolean
  unavailable?: string
  items?: InstrumentCatalogItem[]
  adopted_by?: unknown[]
}

export interface InstrumentEndpointResult {
  release_id: string
  hash_prefix: string
  outcome: 'adopted' | 'skipped'
  reason?: string
  log_pos?: string
  at?: string
}

export interface InstrumentEndpoint {
  name: string
  kind: string
  role: 'authority' | 'follower'
  required: boolean
  cluster_group?: string
  state: 'current' | 'behind' | 'staged' | 'lost' | 'unknown'
  adopted_release_id?: string
  adopted_hash_prefix?: string
  staged_release_id?: string
  staged_hash_prefix?: string
  last_result?: InstrumentEndpointResult
  last_known?: InstrumentEndpointResult
  ack_pending: boolean
  last_seen?: string
  log_pos?: string
  start_mode?: string
  members: string[]
  members_alive: string[]
  deregistered: boolean
}

export interface InstrumentEndpointsResponse {
  status: 'ok' | 'not_configured'
  as_of?: string
  latest_release_id?: string
  latest_hash_prefix?: string
  required_adopters_in_force?: boolean
  items?: InstrumentEndpoint[]
  regression?: InstrumentRegression
}

export interface InstrumentEndpointAcksResponse {
  status: 'ok' | 'not_configured' | 'unknown'
  endpoint?: string
  limit?: string
  items?: InstrumentEndpointResult[]
}

export interface InstrumentActionRequest {
  ref: string
  reason: string
}

export interface InstrumentDeregisterRequest {
  ref: string
  reason: string
  confirm: string
}

export interface InstrumentAdjudicateRequest {
  ref: string
  reason: string
  action: 'handled' | 'false_alarm'
  note?: string
  confirm: 'ADJUDICATE-REGRESSION'
}

export interface InstrumentRegression {
  active: boolean
  kind?: 'higher_release' | 'same_release_other_hash'
  endpoint?: string
  reported_release_id?: string
  reported_hash_prefix?: string
  catalog_head_release_id?: string
  catalog_head_hash_prefix?: string
  since?: string
}

export interface InstrumentActionResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  action: 'resend' | 'resync' | 'clear_staged' | 'resubmit' | 'deregister' | 'adjudicate'
  result: 'applied'
  endpoint?: string
  endpoints?: string[]
  skipped_deregistered?: string[]
  not_forced?: string[]
  staged_cleared?: boolean
  staged_release_id?: string
  was_required?: boolean
  already_deregistered?: boolean
  required_adopters_in_force?: boolean
  adjudication?: 'handled' | 'false_alarm'
  regression?: InstrumentRegression
  event_recorded: boolean
  message?: string
}

export interface InstrumentRiskUpdateRequest {
  base_revision: string
  funding?: InstrumentFundingSection
  market_ioc_enabled?: boolean
  liquidation_feed_enabled?: boolean
  ref: string
  reason: string
}

export interface InstrumentUpdateRequest {
  base_revision: string
  changes: { tick_size?: string; min_price?: string; max_price?: string; limit_tifs?: number; market_tifs?: number; limit?: InstrumentQtyChange; market?: InstrumentQtyChange }
  ref: string
  reason: string
}

export interface InstrumentQtyChange {
  step?: string
  min?: string
  max?: string
}

export interface MatcherAddRequest {
  ref: string
  reason: string
  confirm: string
  instance: number
  instrument_id: number
}

export interface MatcherAddResponse {
  replayed: boolean
  derived_request_id: string
  ref: string
  action: 'matcher_add'
  result: 'applied'
  event_recorded: boolean
  matcher: { instance: string; instrument_id: string; outcome: 'queued' | 'queue_full'; message: string }
}

export interface MatcherInstrumentsResponse {
  instance: string
  instrument_id: string
  send: { queued: string; sent: string; send_failed: string; dropped: string; answered: string; answer_timeouts: string; unrouted: string; last_error?: string; recent_answers: { instrument_id: string; word: string; seq?: string; at_ms: string }[] }
  members_reachable: boolean
  members: { member: string; result: 'added' | 'genesis' | 'bad_id' | 'owned_elsewhere' | 'capacity_full' | 'result_evicted' | 'none'; seq?: string; known_digest: string }[]
  digests_agree: boolean
}

export interface SessionCredentials {
  name: string
  password: string
}

export interface SessionState {
  authenticated: boolean
}

export interface SessionSetup {
  bootstrap_required: boolean
}

export interface ListIntentsQuery {
  from?: string
  to?: string
  intent_id?: string
  derived_request_id?: string
  idempotency_key?: string
  operator?: string
  resource?: string
  state?: 'pending' | 'applied' | 'failed' | 'superseded' | 'cancelled'
  limit?: string
  cursor?: string
}

export interface GetMyHistoryQuery {
  from?: string
  to?: string
  business?: string
  action?: string
  limit?: string
  cursor?: string
}

export interface ListAuditRecordsQuery {
  from?: string
  to?: string
  business?: string
  operator?: string
  action?: string
  limit?: string
  cursor?: string
}

export interface ListFinancialReconciliationDifferencesQuery {
  group?: string
  account?: string
  asset?: string
  cursor?: string
  limit?: string
}

export interface GetAccountPositionsQuery {
  group: string
}

export interface GetRiskMarkPricesQuery {
  group: string
}

export interface GetRiskLiquidationsQuery {
  group: string
  limit?: string
  cursor?: string
}

export interface GetRiskFundingResidualQuery {
  group: string
}

export interface GetCommissionBalancesQuery {
  group: string
}

export interface GetInsuranceLedgerQuery {
  group: string
  limit?: string
  cursor?: string
}

export interface GetRiskStuckReservationsQuery {
  group: string
  limit?: string
  cursor?: string
}

export interface ListFundRequestsQuery {
  limit?: string
  cursor?: string
}

export interface ListInstrumentEndpointAcksQuery {
  limit?: string
}

export interface OperationInfo {
  method: string
  path: string
  // 所需权限；公开端点为 null。
  permission: string | null
  auditTag: string | null
  // 会改状态（非 GET）。
  write: boolean
  // 要求 Idempotency-Key 请求头。
  idempotencyKey: boolean
  request: string | null
  response: string | null
  pathParams: readonly string[]
  queryParams: readonly string[]
}

export const OPERATIONS = {
  serviceOpen: {
    method: 'POST',
    path: '/api/pri/v1/admin/service/open',
    permission: 'service.open',
    auditTag: 'service.open',
    write: true,
    idempotencyKey: true,
    request: 'ServiceOpenRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  serviceClose: {
    method: 'POST',
    path: '/api/pri/v1/admin/service/close',
    permission: 'service.close',
    auditTag: 'service.close',
    write: true,
    idempotencyKey: true,
    request: 'ServiceCloseRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  tradingHalt: {
    method: 'POST',
    path: '/api/pri/v1/admin/trading/halt',
    permission: 'trading.halt',
    auditTag: 'trading.halt',
    write: true,
    idempotencyKey: true,
    request: 'TradingHaltRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  tradingResume: {
    method: 'POST',
    path: '/api/pri/v1/admin/trading/resume',
    permission: 'trading.resume',
    auditTag: 'trading.resume',
    write: true,
    idempotencyKey: true,
    request: 'TradingResumeRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  tradingCloseOnly: {
    method: 'POST',
    path: '/api/pri/v1/admin/trading/close-only',
    permission: 'trading.close_only',
    auditTag: 'trading.close_only',
    write: true,
    idempotencyKey: true,
    request: 'TradingCloseOnlyRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  setSettlementPrice: {
    method: 'POST',
    path: '/api/pri/v1/admin/settlement-price',
    permission: 'settlement.set',
    auditTag: 'settlement.set',
    write: true,
    idempotencyKey: true,
    request: 'SettlementPriceRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  setAccountStatus: {
    method: 'PUT',
    path: '/api/pri/v1/admin/accounts/{account}/status',
    permission: 'account.status.set',
    auditTag: 'account.status.set',
    write: true,
    idempotencyKey: true,
    request: 'StatusRequest',
    response: 'WriteResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  setMark: {
    method: 'POST',
    path: '/api/pri/v1/admin/marks',
    permission: 'mark.set',
    auditTag: 'mark.set',
    write: true,
    idempotencyKey: true,
    request: 'MarkRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  overrideMark: {
    method: 'POST',
    path: '/api/pri/v1/admin/marks/override',
    permission: 'mark.override',
    auditTag: 'mark.override',
    write: true,
    idempotencyKey: true,
    request: 'MarkRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  getState: {
    method: 'GET',
    path: '/api/pri/v1/admin/state',
    permission: 'state.read',
    auditTag: 'state.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'StateResponse',
    pathParams: [],
    queryParams: [],
  },
  listIntents: {
    method: 'GET',
    path: '/api/pri/v1/admin/intents',
    permission: 'audit.read',
    auditTag: 'intents.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'IntentsResponse',
    pathParams: [],
    queryParams: ['from', 'to', 'intent_id', 'derived_request_id', 'idempotency_key', 'operator', 'resource', 'state', 'limit', 'cursor'],
  },
  getMyHistory: {
    method: 'GET',
    path: '/api/pri/v1/admin/me/history',
    permission: 'state.read',
    auditTag: 'history.me',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'MyHistoryResponse',
    pathParams: [],
    queryParams: ['from', 'to', 'business', 'action', 'limit', 'cursor'],
  },
  listAuditRecords: {
    method: 'GET',
    path: '/api/pri/v1/admin/audit/records',
    permission: 'audit.read',
    auditTag: 'audit.records',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AuditRecordsResponse',
    pathParams: [],
    queryParams: ['from', 'to', 'business', 'operator', 'action', 'limit', 'cursor'],
  },
  getFinancialReconciliation: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/reconciliation',
    permission: 'reconcile.read',
    auditTag: 'reconciliation.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'FinancialReconciliationResponse',
    pathParams: [],
    queryParams: [],
  },
  listFinancialReconciliationDifferences: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/reconciliation/{report}/differences',
    permission: 'reconcile.read',
    auditTag: 'reconciliation.differences',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'FinancialReconciliationDifferences',
    pathParams: ['report'],
    queryParams: ['group', 'account', 'asset', 'cursor', 'limit'],
  },
  getRiskFund: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/fund',
    permission: 'risk.read',
    auditTag: 'risk.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'RiskFundResponse',
    pathParams: [],
    queryParams: [],
  },
  getWhoami: {
    method: 'GET',
    path: '/api/pri/v1/admin/whoami',
    permission: 'state.read',
    auditTag: 'whoami',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'WhoamiResponse',
    pathParams: [],
    queryParams: [],
  },
  cancelPending: {
    method: 'DELETE',
    path: '/api/pri/v1/admin/pending/{intent_id}',
    permission: 'pending.cancel',
    auditTag: 'pending.cancel',
    write: true,
    idempotencyKey: true,
    request: 'CancelRequest',
    response: 'CancelResponse',
    pathParams: ['intent_id'],
    queryParams: [],
  },
  getOpenInterest: {
    method: 'GET',
    path: '/api/pri/v1/admin/stats/open-interest',
    permission: 'state.read',
    auditTag: 'open_interest.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'OpenInterestResponse',
    pathParams: [],
    queryParams: [],
  },
  openSystemAccount: {
    method: 'POST',
    path: '/api/pri/v1/admin/system-accounts',
    permission: 'system.account.open',
    auditTag: 'system.account.open',
    write: true,
    idempotencyKey: true,
    request: 'SystemAccountOpenRequest',
    response: 'SystemAccountResult',
    pathParams: [],
    queryParams: [],
  },
  listSystemAccounts: {
    method: 'GET',
    path: '/api/pri/v1/admin/system-accounts',
    permission: 'state.read',
    auditTag: 'system_accounts.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: [],
  },
  adjustAccount: {
    method: 'POST',
    path: '/api/pri/v1/admin/ledger/adjust',
    permission: 'ledger.adjust',
    auditTag: 'ledger.adjust',
    write: true,
    idempotencyKey: true,
    request: 'AdjustRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  adjustInsuranceFund: {
    method: 'POST',
    path: '/api/pri/v1/admin/insurance/adjust',
    permission: 'insurance.fund',
    auditTag: 'insurance.fund',
    write: true,
    idempotencyKey: true,
    request: 'InsuranceAdjustRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  freezeUser: {
    method: 'POST',
    path: '/api/pri/v1/admin/users/{user}/freeze',
    permission: 'user.freeze',
    auditTag: 'user.freeze',
    write: true,
    idempotencyKey: true,
    request: 'FreezeUserRequest',
    response: 'WriteResponse',
    pathParams: ['user'],
    queryParams: [],
  },
  unfreezeUser: {
    method: 'POST',
    path: '/api/pri/v1/admin/users/{user}/unfreeze',
    permission: 'user.unfreeze',
    auditTag: 'user.unfreeze',
    write: true,
    idempotencyKey: true,
    request: 'UnfreezeUserRequest',
    response: 'UnfreezeUserResponse',
    pathParams: ['user'],
    queryParams: [],
  },
  healthz: {
    method: 'GET',
    path: '/api/pri/v1/admin/healthz',
    permission: null,
    auditTag: 'healthz',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'Health',
    pathParams: [],
    queryParams: [],
  },
  setAccountDisposition: {
    method: 'PUT',
    path: '/api/pri/v1/admin/accounts/{account}/disposition',
    permission: 'account.disposition.set',
    auditTag: 'account.disposition.set',
    write: true,
    idempotencyKey: true,
    request: 'DispositionRequest',
    response: 'WriteResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  retryLiquidation: {
    method: 'POST',
    path: '/api/pri/v1/admin/accounts/{account}/liquidation/retry',
    permission: 'liquidation.retry',
    auditTag: 'liquidation.retry',
    write: true,
    idempotencyKey: true,
    request: 'LiquidationRetryRequest',
    response: 'WriteResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  reconcileUser: {
    method: 'GET',
    path: '/api/pri/v1/admin/users/{user}/reconcile',
    permission: 'risk.read',
    auditTag: 'user.reconcile',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReconcileResponse',
    pathParams: ['user'],
    queryParams: [],
  },
  releaseRestrictedFunds: {
    method: 'POST',
    path: '/api/pri/v1/admin/ledger/release-restricted',
    permission: 'ledger.release_restricted',
    auditTag: 'ledger.release_restricted',
    write: true,
    idempotencyKey: true,
    request: 'ReleaseRestrictedRequest',
    response: 'WriteResponse',
    pathParams: [],
    queryParams: [],
  },
  closeFundsRequest: {
    method: 'POST',
    path: '/api/pri/v1/admin/funds/requests/close',
    permission: 'funds.close',
    auditTag: 'funds.close',
    write: true,
    idempotencyKey: true,
    request: 'CloseFundsRequestRequest',
    response: 'CloseFundsRequestResponse',
    pathParams: [],
    queryParams: [],
  },
  getIamCatalog: {
    method: 'GET',
    path: '/api/pri/v1/admin/iam/catalog',
    permission: 'iam.read',
    auditTag: 'iam.catalog',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'IamCatalogResponse',
    pathParams: [],
    queryParams: [],
  },
  listIamAdmins: {
    method: 'GET',
    path: '/api/pri/v1/admin/iam/admins',
    permission: 'iam.read',
    auditTag: 'iam.admins',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'IamAdminsResponse',
    pathParams: [],
    queryParams: [],
  },
  createIamAdmin: {
    method: 'POST',
    path: '/api/pri/v1/admin/iam/admins',
    permission: 'iam.write',
    auditTag: 'iam.admin.create',
    write: true,
    idempotencyKey: true,
    request: 'IamCreateRequest',
    response: 'IamWriteResponse',
    pathParams: [],
    queryParams: [],
  },
  updateIamAdmin: {
    method: 'PUT',
    path: '/api/pri/v1/admin/iam/admins/{name}',
    permission: 'iam.write',
    auditTag: 'iam.admin.update',
    write: true,
    idempotencyKey: true,
    request: 'IamUpdateRequest',
    response: 'IamWriteResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  disableIamAdmin: {
    method: 'POST',
    path: '/api/pri/v1/admin/iam/admins/{name}/disable',
    permission: 'iam.write',
    auditTag: 'iam.admin.disable',
    write: true,
    idempotencyKey: true,
    request: 'IamToggleRequest',
    response: 'IamWriteResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  enableIamAdmin: {
    method: 'POST',
    path: '/api/pri/v1/admin/iam/admins/{name}/enable',
    permission: 'iam.write',
    auditTag: 'iam.admin.enable',
    write: true,
    idempotencyKey: true,
    request: 'IamToggleRequest',
    response: 'IamWriteResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  listIamRoles: {
    method: 'GET',
    path: '/api/pri/v1/admin/iam/roles',
    permission: 'iam.read',
    auditTag: 'iam.roles',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'IamRolesResponse',
    pathParams: [],
    queryParams: [],
  },
  createIamRole: {
    method: 'POST',
    path: '/api/pri/v1/admin/iam/roles',
    permission: 'iam.write',
    auditTag: 'iam.role.create',
    write: true,
    idempotencyKey: true,
    request: 'IamRoleCreateRequest',
    response: 'IamRoleWriteResponse',
    pathParams: [],
    queryParams: [],
  },
  updateIamRole: {
    method: 'PUT',
    path: '/api/pri/v1/admin/iam/roles/{role}',
    permission: 'iam.write',
    auditTag: 'iam.role.update',
    write: true,
    idempotencyKey: true,
    request: 'IamRoleUpdateRequest',
    response: 'IamRoleWriteResponse',
    pathParams: ['role'],
    queryParams: [],
  },
  getAnalyticsStatus: {
    method: 'GET',
    path: '/api/pri/v1/admin/analytics/status',
    permission: 'risk.read',
    auditTag: 'analytics.status.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AnalyticsStatusResponse',
    pathParams: [],
    queryParams: [],
  },
  listSubsystems: {
    method: 'GET',
    path: '/api/pri/v1/admin/subsystems',
    permission: 'state.read',
    auditTag: 'subsystems.list',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'SubsystemsResponse',
    pathParams: [],
    queryParams: [],
  },
  pauseSubsystem: {
    method: 'POST',
    path: '/api/pri/v1/admin/subsystems/{id}/pause',
    permission: 'subsystem.pause',
    auditTag: 'subsystem.pause',
    write: true,
    idempotencyKey: true,
    request: 'SubsystemControlRequest',
    response: 'SubsystemControlResponse',
    pathParams: ['id'],
    queryParams: [],
  },
  resumeSubsystem: {
    method: 'POST',
    path: '/api/pri/v1/admin/subsystems/{id}/resume',
    permission: 'subsystem.resume',
    auditTag: 'subsystem.resume',
    write: true,
    idempotencyKey: true,
    request: 'SubsystemControlRequest',
    response: 'SubsystemControlResponse',
    pathParams: ['id'],
    queryParams: [],
  },
  closePosition: {
    method: 'POST',
    path: '/api/pri/v1/admin/accounts/{account}/positions/close',
    permission: 'position.close',
    auditTag: 'position.close',
    write: true,
    idempotencyKey: true,
    request: 'PositionCloseRequest',
    response: 'PositionCloseResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  getAccountPositions: {
    method: 'GET',
    path: '/api/pri/v1/admin/accounts/{account}/positions',
    permission: 'risk.read',
    auditTag: 'positions.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AccountPositionsResponse',
    pathParams: ['account'],
    queryParams: ['group'],
  },
  getRiskMarkPrices: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/mark-prices',
    permission: 'risk.read',
    auditTag: 'marks.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group'],
  },
  getRiskLiquidations: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/liquidations',
    permission: 'state.read',
    auditTag: 'liquidations.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group', 'limit', 'cursor'],
  },
  getRiskFundingResidual: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/funding-residue',
    permission: 'risk.read',
    auditTag: 'funding_residual.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group'],
  },
  getCommissionBalances: {
    method: 'GET',
    path: '/api/pri/v1/admin/funds/commission-balances',
    permission: 'risk.read',
    auditTag: 'commission_balances.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group'],
  },
  getInsuranceLedger: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/insurance-ledger',
    permission: 'risk.read',
    auditTag: 'insurance_ledger.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group', 'limit', 'cursor'],
  },
  getRiskStuckReservations: {
    method: 'GET',
    path: '/api/pri/v1/admin/risk/stuck-reservations',
    permission: 'risk.read',
    auditTag: 'stuck_reservations.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['group', 'limit', 'cursor'],
  },
  getAccount: {
    method: 'GET',
    path: '/api/pri/v1/admin/accounts/{account}',
    permission: 'state.read',
    auditTag: 'account.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AccountReadResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  getAccountBalances: {
    method: 'GET',
    path: '/api/pri/v1/admin/accounts/{account}/balances',
    permission: 'risk.read',
    auditTag: 'balances.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AccountReadResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  listFundRequests: {
    method: 'GET',
    path: '/api/pri/v1/admin/funds/requests',
    permission: 'risk.read',
    auditTag: 'fund_requests.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'ReadListResponse',
    pathParams: [],
    queryParams: ['limit', 'cursor'],
  },
  pinAccountTier: {
    method: 'POST',
    path: '/api/pri/v1/admin/accounts/{account}/tier/pin',
    permission: 'tier.pin',
    auditTag: 'tier.pin',
    write: true,
    idempotencyKey: true,
    request: 'TierPinRequest',
    response: 'TierWriteResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  unpinAccountTier: {
    method: 'POST',
    path: '/api/pri/v1/admin/accounts/{account}/tier/unpin',
    permission: 'tier.pin',
    auditTag: 'tier.unpin',
    write: true,
    idempotencyKey: true,
    request: 'TierUnpinRequest',
    response: 'TierWriteResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  getAccountTier: {
    method: 'GET',
    path: '/api/pri/v1/admin/accounts/{account}/tier',
    permission: 'risk.read',
    auditTag: 'tier.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'AccountTierResponse',
    pathParams: ['account'],
    queryParams: [],
  },
  bootstrapInstruments: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/bootstrap',
    permission: 'instrument.bootstrap',
    auditTag: 'instrument.bootstrap',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentBootstrapRequest',
    response: 'InstrumentWriteResponse',
    pathParams: [],
    queryParams: [],
  },
  getInstrumentAssets: {
    method: 'GET',
    path: '/api/pri/v1/admin/instruments/assets',
    permission: 'state.read',
    auditTag: 'instrument.assets.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'InstrumentAssetsResponse',
    pathParams: [],
    queryParams: [],
  },
  registerInstrumentAsset: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/assets',
    permission: 'instrument.asset.register',
    auditTag: 'instrument.asset.register',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentAssetRegisterRequest',
    response: 'InstrumentAssetRegisterResponse',
    pathParams: [],
    queryParams: [],
  },
  registerInstrument: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/register',
    permission: 'instrument.register',
    auditTag: 'instrument.register',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentRegisterRequest',
    response: 'InstrumentWriteResponse',
    pathParams: [],
    queryParams: [],
  },
  listInstrument: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/{symbol}/list',
    permission: 'instrument.list',
    auditTag: 'instrument.list',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentListRequest',
    response: 'InstrumentWriteResponse',
    pathParams: ['symbol'],
    queryParams: [],
  },
  updateInstrument: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/{symbol}/update',
    permission: 'instrument.update',
    auditTag: 'instrument.update',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentUpdateRequest',
    response: 'InstrumentWriteResponse',
    pathParams: ['symbol'],
    queryParams: [],
  },
  updateInstrumentRisk: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/{symbol}/risk',
    permission: 'instrument.update',
    auditTag: 'instrument.risk.update',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentRiskUpdateRequest',
    response: 'InstrumentWriteResponse',
    pathParams: ['symbol'],
    queryParams: [],
  },
  delistInstrument: {
    method: 'POST',
    path: '/api/pri/v1/admin/instruments/{symbol}/delist',
    permission: 'instrument.delist',
    auditTag: 'instrument.delist',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentDelistRequest',
    response: 'InstrumentWriteResponse',
    pathParams: ['symbol'],
    queryParams: [],
  },
  getInstruments: {
    method: 'GET',
    path: '/api/pri/v1/admin/instruments',
    permission: 'state.read',
    auditTag: 'instruments.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'InstrumentsResponse',
    pathParams: [],
    queryParams: [],
  },
  listInstrumentEndpoints: {
    method: 'GET',
    path: '/api/pri/v1/admin/instrument-endpoints',
    permission: 'state.read',
    auditTag: 'instrument_endpoints.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'InstrumentEndpointsResponse',
    pathParams: [],
    queryParams: [],
  },
  listInstrumentEndpointAcks: {
    method: 'GET',
    path: '/api/pri/v1/admin/instrument-endpoints/{name}/acks',
    permission: 'state.read',
    auditTag: 'instrument_endpoint_acks.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'InstrumentEndpointAcksResponse',
    pathParams: ['name'],
    queryParams: ['limit'],
  },
  resendInstrumentEndpoint: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/{name}/resend',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_endpoint.resend',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentActionRequest',
    response: 'InstrumentActionResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  resyncInstrumentEndpoint: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/{name}/resync',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_endpoint.resync',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentActionRequest',
    response: 'InstrumentActionResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  clearInstrumentEndpointStaged: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/{name}/clear-staged',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_endpoint.clear_staged',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentActionRequest',
    response: 'InstrumentActionResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  resubmitInstrumentGroup: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/{group}/resubmit',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_group.resubmit',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentActionRequest',
    response: 'InstrumentActionResponse',
    pathParams: ['group'],
    queryParams: [],
  },
  deregisterInstrumentEndpoint: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/{name}/deregister',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_endpoint.deregister',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentDeregisterRequest',
    response: 'InstrumentActionResponse',
    pathParams: ['name'],
    queryParams: [],
  },
  adjudicateAuthorityRegression: {
    method: 'POST',
    path: '/api/pri/v1/admin/instrument-endpoints/authority-regression/adjudicate',
    permission: 'instrument.endpoints',
    auditTag: 'instrument_regression.adjudicate',
    write: true,
    idempotencyKey: true,
    request: 'InstrumentAdjudicateRequest',
    response: 'InstrumentActionResponse',
    pathParams: [],
    queryParams: [],
  },
  addMatcherInstrument: {
    method: 'POST',
    path: '/api/pri/v1/admin/matcher/instruments',
    permission: 'instrument.list',
    auditTag: 'matcher_instrument.add',
    write: true,
    idempotencyKey: true,
    request: 'MatcherAddRequest',
    response: 'MatcherAddResponse',
    pathParams: [],
    queryParams: [],
  },
  getMatcherInstruments: {
    method: 'GET',
    path: '/api/pri/v1/admin/matcher/instances/{instance}/instruments/{id}',
    permission: 'state.read',
    auditTag: 'matcher_instruments.read',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'MatcherInstrumentsResponse',
    pathParams: ['instance', 'id'],
    queryParams: [],
  },
  getSessionStatus: {
    method: 'GET',
    path: '/api/pri/v1/admin/session/status',
    permission: null,
    auditTag: 'session.status',
    write: false,
    idempotencyKey: false,
    request: null,
    response: 'SessionSetup',
    pathParams: [],
    queryParams: [],
  },
  bootstrapSession: {
    method: 'POST',
    path: '/api/pri/v1/admin/session/bootstrap',
    permission: null,
    auditTag: 'session.bootstrap',
    write: true,
    idempotencyKey: false,
    request: 'SessionCredentials',
    response: 'SessionState',
    pathParams: [],
    queryParams: [],
  },
  loginSession: {
    method: 'POST',
    path: '/api/pri/v1/admin/session/login',
    permission: null,
    auditTag: 'session.login',
    write: true,
    idempotencyKey: false,
    request: 'SessionCredentials',
    response: 'SessionState',
    pathParams: [],
    queryParams: [],
  },
  logoutSession: {
    method: 'POST',
    path: '/api/pri/v1/admin/session/logout',
    permission: null,
    auditTag: 'session.logout',
    write: true,
    idempotencyKey: false,
    request: null,
    response: 'SessionState',
    pathParams: [],
    queryParams: [],
  },
} as const satisfies Record<string, OperationInfo>

export type OperationId = keyof typeof OPERATIONS

export interface ErrorCodeInfo {
  code: number
  http: number
  retry: string
  note: string
}

export const ERROR_CODES: readonly ErrorCodeInfo[] = [{
  code: 1001,
  http: 422,
  retry: 'never',
  note: '参数不合规（请求头、请求体、路径或本接口专属字段）；此时没有发任何东西给风控',
}, {
  code: 1017,
  http: 404,
  retry: 'never',
  note: '没有这个端点；或 DELETE /pending 的意图不存在（或操作员无权取消它，对外同一个回答）',
}, {
  code: 1021,
  http: 405,
  retry: 'never',
  note: '路径存在但方法不对（已通过认证才会看到）',
}, {
  code: 2013,
  http: 401,
  retry: 'never',
  note: '操作员认证失败（缺头、格式错、令牌不对、来源不在白名单——永远同一个回答）',
}, {
  code: 2014,
  http: 403,
  retry: 'never',
  note: '操作员无此端点所需权限',
}, {
  code: 3014,
  http: 429,
  retry: 'after_wait',
  note: '每操作员每分钟写请求超限（trading.halt 例外）；审计查询同时进行的超过全局上限 2',
}, {
  code: 6002,
  http: 409,
  retry: 'after_own_action',
  note: '同一 Idempotency-Key 配了不同的请求体',
}, {
  code: 6003,
  http: 409,
  retry: 'after_wait',
  note: '同一 Idempotency-Key、同体的上一次请求仍在处理（data 带 request_id）',
}, {
  code: 6006,
  http: 409,
  retry: 'never',
  note: '意图已是终态，不能取消',
}, {
  code: 9001,
  http: 503,
  retry: 'backoff',
  note: '审计降级、幂等记录过多、审计写不进去、没有任何组可达（命令保持待生效并继续重发）、账户权威未配置或不可达',
}, {
  code: 9006,
  http: 502,
  retry: 'after_wait',
  note: '并非每个目标组都确认；data 逐组列出，待生效的会继续重发',
}, {
  code: 6014,
  http: 409,
  retry: 'after_own_action',
  note: '管理员与自定义角色变更违反规则（reason：self_change、name_taken、exclusion_violation、last_super_admin、last_halt_holder、file_managed、sources_required、sources_invalid）；确定没有执行',
}]
