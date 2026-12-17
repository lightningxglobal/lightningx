import type { FinancialReconciliationResponse, FinancialReconciliationDifferences, ListFinancialReconciliationDifferencesQuery } from './generated/adminApi.ts'
import type { InstrumentAssetRegisterRequest, InstrumentAssetRegisterResponse, InstrumentAssetsResponse } from './generated/adminApi.ts'
import type {
  AccountPositionsResponse,
  AnalyticsStatusResponse,
  AccountReadResponse,
  LiquidationRetryRequest,
  ReadListResponse,
  AdjustRequest,
  CancelRequest,
  CancelResponse,
  CloseFundsRequestRequest,
  CloseFundsRequestResponse,
  DispositionRequest,
  FreezeUserRequest,
  InsuranceAdjustRequest,
  ListIntentsQuery,
  OpenInterestResponse,
  IntentsResponse,
  InstrumentActionRequest,
  InstrumentActionResponse,
  InstrumentAdjudicateRequest,
  InstrumentDelistRequest,
  InstrumentRiskUpdateRequest,
  InstrumentUpdateRequest,
  InstrumentDeregisterRequest,
  InstrumentEndpointAcksResponse,
  MatcherAddRequest,
  MatcherAddResponse,
  MatcherInstrumentsResponse,
  InstrumentEndpointsResponse,
  InstrumentListRequest,
  InstrumentBootstrapRequest,
  InstrumentRegisterRequest,
  InstrumentsResponse,
  InstrumentWriteResponse,
  MarkRequest,
  PositionCloseRequest,
  TierPinRequest,
  TierUnpinRequest,
  TierWriteResponse,
  AccountTierResponse,
  PositionCloseResponse,
  ReconcileResponse,
  ReleaseRestrictedRequest,
  RiskFundResponse,
  ServiceCloseRequest,
  ServiceOpenRequest,
  SettlementPriceRequest,
  StatusRequest,
  SubsystemControlRequest,
  SubsystemControlResponse,
  SubsystemsResponse,
  SystemAccountOpenRequest,
  SystemAccountResult,
  TradingCloseOnlyRequest,
  TradingHaltRequest,
  TradingResumeRequest,
  UnfreezeUserRequest,
  UnfreezeUserResponse,
  WriteResponse,
} from './generated/adminApi.ts'
import type { StateResponse, Whoami } from './types.ts'

// 写请求选项：幂等键必须由调用方给（1–64 字节）。客户端不自己生成键，也不自动重试写。
export interface WriteOpts {
  proof?: string
  idempotencyKey: string
  signal?: AbortSignal
}

// 分页读口的查询（limit 默认 100、最大 1000；cursor 是上一页 next_cursor 的原值）。
export interface PageQuery {
  limit?: string
  cursor?: string
}

export interface AdminApi {
  sessionStatus(): Promise<{ bootstrap_required: boolean; totp_required?: boolean }>
  signIn(name: string, password: string, bootstrap: boolean, code?: string): Promise<string | undefined>
  signOut(): Promise<void>
  whoami(): Promise<Whoami>
  state(signal?: AbortSignal): Promise<StateResponse>
  getAnalyticsStatus(signal?: AbortSignal): Promise<AnalyticsStatusResponse>
  riskFund(signal?: AbortSignal): Promise<RiskFundResponse>
  getFinancialReconciliation(signal?: AbortSignal): Promise<FinancialReconciliationResponse>
  listFinancialReconciliationDifferences(report: string, query?: ListFinancialReconciliationDifferencesQuery, signal?: AbortSignal): Promise<FinancialReconciliationDifferences>
  reconcile(user: string, signal?: AbortSignal): Promise<ReconcileResponse>
  intents(query?: ListIntentsQuery, signal?: AbortSignal): Promise<IntentsResponse>

  serviceOpen(body: ServiceOpenRequest, o: WriteOpts): Promise<WriteResponse>
  serviceClose(body: ServiceCloseRequest, o: WriteOpts): Promise<WriteResponse>
  tradingHalt(body: TradingHaltRequest, o: WriteOpts): Promise<WriteResponse>
  tradingResume(body: TradingResumeRequest, o: WriteOpts): Promise<WriteResponse>
  tradingCloseOnly(body: TradingCloseOnlyRequest, o: WriteOpts): Promise<WriteResponse>
  settlementPrice(body: SettlementPriceRequest, o: WriteOpts): Promise<WriteResponse>
  overrideMark(body: MarkRequest, o: WriteOpts): Promise<WriteResponse>
  marks(body: MarkRequest, o: WriteOpts): Promise<WriteResponse>
  accountStatus(account: string, body: StatusRequest, o: WriteOpts): Promise<WriteResponse>
  accountDisposition(account: string, body: DispositionRequest, o: WriteOpts): Promise<WriteResponse>
  freezeUser(user: string, body: FreezeUserRequest, o: WriteOpts): Promise<WriteResponse>
  unfreezeUser(user: string, body: UnfreezeUserRequest, o: WriteOpts): Promise<UnfreezeUserResponse>
  ledgerAdjust(body: AdjustRequest, o: WriteOpts): Promise<WriteResponse>
  insuranceAdjust(body: InsuranceAdjustRequest, o: WriteOpts): Promise<WriteResponse>
  releaseRestricted(body: ReleaseRestrictedRequest, o: WriteOpts): Promise<WriteResponse>
  closeFundsRequest(body: CloseFundsRequestRequest, o: WriteOpts): Promise<CloseFundsRequestResponse>
  cancelPending(intentId: string, body: CancelRequest, o: WriteOpts): Promise<CancelResponse>
  // 单人开通（POST /api/pri/v1/admin/system-accounts，system.account.open）：无提议／批准两步。
  systemAccountOpen(body: SystemAccountOpenRequest, o: WriteOpts): Promise<SystemAccountResult>
  // 子系统进程工作线程的暂停／继续（不是交易暂停）。列表是读（state.read），指令是写（subsystem.pause／subsystem.resume）。
  listSubsystems(signal?: AbortSignal): Promise<SubsystemsResponse>
  pauseSubsystem(id: string, body: SubsystemControlRequest, o: WriteOpts): Promise<SubsystemControlResponse>
  resumeSubsystem(id: string, body: SubsystemControlRequest, o: WriteOpts): Promise<SubsystemControlResponse>
  // 账户持仓读口（risk.read）：状态为 not_supported／unavailable 等是具名状态，不是错误。
  getPositions(account: string, group: string, signal?: AbortSignal): Promise<AccountPositionsResponse>
  // 手工平仓（position.close）：向市场发只减仓 IOC（真实成交价、尽力一次，可部分成交）；单人，高危，先审计后发。
  closePosition(account: string, body: PositionCloseRequest, o: WriteOpts): Promise<PositionCloseResponse>
  // 用户等级（账户服务）：读要 risk.read，具名状态（not_supported 等）不是错误；pin／unpin 要 tier.pin，单人，高危，先审计后发。
  getAccountTier(account: string, signal?: AbortSignal): Promise<AccountTierResponse>
  pinAccountTier(account: string, body: TierPinRequest, o: WriteOpts): Promise<TierWriteResponse>
  unpinAccountTier(account: string, body: TierUnpinRequest, o: WriteOpts): Promise<TierWriteResponse>
  // 合约目录（先登记、后上币、再下币）：读 state.read，具名状态（not_supported 等）不是错误；写要 instrument.register／instrument.list／instrument.update／instrument.delist，单人，高危，先审计后发。
  // 写成功的 published 只表示已发布，不表示已生效；采用情况看 adopted_by。
  getInstrumentAssets(signal?: AbortSignal): Promise<InstrumentAssetsResponse>
  registerInstrumentAsset(body: InstrumentAssetRegisterRequest, o: WriteOpts): Promise<InstrumentAssetRegisterResponse>
  getInstrumentCatalog(signal?: AbortSignal): Promise<InstrumentsResponse>
  // 初始化合约目录（一次性，只在目录库还没有任何 release 时）：资产与首批合约（显式编号）一次写成第一份 release，之后逐个上币；instrument.bootstrap，单人，高危。
  bootstrapInstruments(body: InstrumentBootstrapRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  registerInstrument(body: InstrumentRegisterRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  listInstrument(symbol: string, body: InstrumentListRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  updateInstrument(symbol: string, body: InstrumentUpdateRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  // 修改已上币合约的资金费（POST /api/pri/v1/admin/instruments/{symbol}/risk，instrument.update）：只改资金费，不要求先暂停，每次抬高目录修订号。
  updateInstrumentRisk(symbol: string, body: InstrumentRiskUpdateRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  delistInstrument(symbol: string, body: InstrumentDelistRequest, o: WriteOpts): Promise<InstrumentWriteResponse>
  // 合约更新推送的状态（只读，state.read）：每个端点一行，状态为 current／behind／staged／lost／unknown 的事实；status 为 not_configured 是具名状态，不是错误。
  // acks 是该端点最近的确认记录（新的在前）；name 含斜杠（如 riskd/group-1），由实现按路径段编码。
  listInstrumentEndpoints(signal?: AbortSignal): Promise<InstrumentEndpointsResponse>
  listInstrumentEndpointAcks(name: string, limit?: number, signal?: AbortSignal): Promise<InstrumentEndpointAcksResponse>
  // 撮合侧的记录（只读，state.read）：adminapid 对某撮合实例的发送状态、撮合记录下来的应答词、各成员读口的报告。只记录，页面不据应答词做任何决定。
  getMatcherInstruments(instance: string, id: string, signal?: AbortSignal): Promise<MatcherInstrumentsResponse>
  addMatcherInstrument(body: MatcherAddRequest, o: WriteOpts): Promise<MatcherAddResponse>
  // 合约更新推送的人工动作（instrument.endpoints，单人，先审计后执行）：重发、重新同步、清除暂存、对集群组重提、注销端点（高危，键入端点名）、裁决权威倒退（高危，键入确认串）。
  // 都不改变端点「已采用什么」（那只由它的心跳说了算）；被拒是 409/6006，data 里 reason 是封闭词集合（404 是 unknown_endpoint／unknown_group）。name 含斜杠，由实现按路径段编码。
  resendInstrumentEndpoint(name: string, body: InstrumentActionRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  resyncInstrumentEndpoint(name: string, body: InstrumentActionRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  clearInstrumentEndpointStaged(name: string, body: InstrumentActionRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  resubmitInstrumentGroup(group: string, body: InstrumentActionRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  deregisterInstrumentEndpoint(name: string, body: InstrumentDeregisterRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  adjudicateAuthorityRegression(body: InstrumentAdjudicateRequest, o: WriteOpts): Promise<InstrumentActionResponse>
  // 风控与账户服务只读口（risk.read／state.read）：具名状态（not_supported／unauthorized／unknown／unavailable／not_configured）不是错误；行原样透传。
  riskMarkPrices(group: string, signal?: AbortSignal): Promise<ReadListResponse>
  riskLiquidations(group: string, page?: PageQuery, signal?: AbortSignal): Promise<ReadListResponse>
  riskFundingResidual(group: string, signal?: AbortSignal): Promise<ReadListResponse>
  getCommissionBalances(group: string, signal?: AbortSignal): Promise<ReadListResponse>
  riskInsuranceLedger(group: string, page?: PageQuery, signal?: AbortSignal): Promise<ReadListResponse>
  riskStuckReservations(group: string, page?: PageQuery, signal?: AbortSignal): Promise<ReadListResponse>
  getAccount(account: string, signal?: AbortSignal): Promise<AccountReadResponse>
  getAccountBalances(account: string, signal?: AbortSignal): Promise<AccountReadResponse>
  listFundRequests(page?: PageQuery, signal?: AbortSignal): Promise<ReadListResponse>
  listSystemAccounts(signal?: AbortSignal): Promise<ReadListResponse>
  // 强平重试（liquidation.retry）：单人，先审计后发；instrument 是十进制字符串，0＝全仓池。
  retryLiquidation(account: string, body: LiquidationRetryRequest, o: WriteOpts): Promise<WriteResponse>
  // 持仓量汇总（state.read，PD537）：不同风控组按合约相加；status 为具名状态（not_supported 等）不是错误；long／short 是十进制字符串，原样展示、Web 不运算。
  getOpenInterest(signal?: AbortSignal): Promise<OpenInterestResponse>
}

// 后台按错误信封返回的错误（admin-openapi.json 的 Error）。retryAfterMs 保持十进制字符串。
export class ApiError extends Error {
  readonly status: number
  readonly errCode: number
  readonly errMsg: string
  readonly retry: string
  readonly retryAfterMs: string
  readonly requestId: string
  // 仅 9001 恒有；取值见生成枚举 Error.reason，未知值照样透传（由 errors.ts 回退）。
  readonly reason: string | undefined
  // 9006／9001 的逐组结果，或 6003 的 [{name,value}]；形状由 errors.ts 判别。
  readonly data: unknown[] | undefined

  constructor(f: { status: number; errCode: number; errMsg: string; retry: string; retryAfterMs: string; requestId: string; reason?: string; data?: unknown[] }) {
    super(`admin api error ${f.errCode} ${f.errMsg}`)
    this.name = 'ApiError'
    this.status = f.status
    this.errCode = f.errCode
    this.errMsg = f.errMsg
    this.retry = f.retry
    this.retryAfterMs = f.retryAfterMs
    this.requestId = f.requestId
    this.reason = f.reason
    this.data = f.data
  }
}

// 连不上后台（网络层失败）。
export class UnreachableError extends Error {
  constructor() {
    super('admin api unreachable')
    this.name = 'UnreachableError'
  }
}

// 后台（或中间设备）回了不是错误信封的东西：HTTP 状态不对、不是 JSON、或形状不对。
export class BadResponseError extends Error {
  readonly status: number

  constructor(status: number, what: string) {
    super(`admin api bad response (${status}): ${what}`)
    this.name = 'BadResponseError'
    this.status = status
  }
}

// 认证失败的错误码（令牌不在操作员文件里）。
export const ERR_AUTH_FAILED = 2013
// 权限不足。
export const ERR_FORBIDDEN = 2014

export type ApiFactory = (getToken: () => string | null, base?: string) => AdminApi
