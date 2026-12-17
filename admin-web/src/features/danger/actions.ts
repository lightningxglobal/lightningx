import type { AdminApi } from '../../api/client.ts'
import {
  ENUM_VALUES,
  OPERATIONS,
  type AdjustRequest,
  type CancelRequest,
  type CloseFundsRequestRequest,
  type CloseFundsRequestResponse,
  type DispositionRequest,
  type FreezeUserRequest,
  type InsuranceAdjustRequest,
  type InstrumentActionRequest,
  type InstrumentActionResponse,
  type InstrumentAssetRegisterRequest,
  type InstrumentAssetRegisterResponse,
  type InstrumentAdjudicateRequest,
  type InstrumentDelistRequest,
  type InstrumentRiskUpdateRequest,
  type InstrumentUpdateRequest,
  type InstrumentDeregisterRequest,
  type InstrumentListRequest,
  type InstrumentBootstrapRequest,
  type InstrumentRegisterRequest,
  type InstrumentWriteResponse,
  type MatcherAddRequest,
  type MatcherAddResponse,
  type LiquidationRetryRequest,
  type MarkRequest,
  type PositionCloseRequest,
  type PositionCloseResponse,
  type ReleaseRestrictedRequest,
  type SettlementPriceRequest,
  type SubsystemControlRequest,
  type SubsystemControlResponse,
  type TierPinRequest,
  type TierUnpinRequest,
  type TierWriteResponse,
  type SystemAccountOpenRequest,
  type SystemAccountResult,
  type OperationId,
  type ServiceCloseRequest,
  type ServiceOpenRequest,
  type StatusRequest,
  type TradingCloseOnlyRequest,
  type TradingHaltRequest,
  type TradingResumeRequest,
  type UnfreezeUserRequest,
  type UnfreezeUserResponse,
  type WriteResponse,
} from '../../api/generated/adminApi.ts'
import type { FeatureId } from '../../api/generated/features.ts'
import { WRITE_ACTIONS } from './actionsWrite.ts'
import { parseSourcesText } from '../../api/iamRules.ts'
import { IAM_OPERATIONS, useIamApi, type AdminSwitchRequest, type CreateAdminRequest, type IamOperationId, type IamWriteResponse, type RoleBody, type SetAdminRolesRequest } from '../../api/iam.ts'

// 危险操作的声明表：每个操作怎么拼请求、键入什么确认、后端 confirm 何时自动填入。
// 后端 confirm 的取值来自生成枚举，不手写；键入确认（前端护栏）与后端 confirm 是两回事。

export const ACTION_IDS = ['haltAll', 'haltInstrument', 'resumeAll', 'resumeInstrument', 'loosenToCloseOnly', 'closeOnly', 'serviceClose', 'serviceOpen', 'cancelPending', 'freezeUser', 'unfreezeUser', 'setAccountStatus', 'setAccountDisposition', 'createAdmin', 'setAdminRoles', 'disableAdmin', 'enableAdmin', 'createRole', 'updateRole', 'setMark', 'overrideMark', 'setSettlement', 'adjustLedger', 'adjustInsurance', 'releaseRestricted', 'closeFundsRequest', 'openSystemAccount', 'pauseSubsystem', 'resumeSubsystem', 'closePosition', 'retryLiquidation', 'pinTier', 'unpinTier', 'bootstrapCatalog', 'registerInstrumentAsset', 'registerInstrument', 'listInstrument', 'updateInstrument', 'updateInstrumentRisk', 'delistInstrument', 'addMatcherInstrument', 'resendEndpoint', 'resyncEndpoint', 'clearStagedEndpoint', 'resubmitGroup', 'deregisterEndpoint', 'adjudicateRegression'] as const
export type ActionId = (typeof ACTION_IDS)[number]

// 账户与用户页的字段；别的页的表单可以不带（缺省按空处理）。
export interface AccountFields {
  // 用户号、账户号（十进制字符串）、限制标志（整组替换，[] 清除）、处置档位、版本（毫秒 Unix 时间，字符串）
  user: string
  account: string
  flags: string[]
  tier: string
  version: string
}

export interface FormValues extends Partial<AccountFields> {
  ref: string
  reason: string
  // 具体组号或 all
  group: string
  instrument: string
  intentId: string
  // 访问控制页（IAM）的表单内容：名称、角色、功能项档位等；请求体由各操作自己从里面拼。
  payload?: Record<string, unknown>
}

export interface BuiltRequest {
  operationId: OperationId | IamOperationId
  method: string
  path: string
  pathArgs: Record<string, string>
  body: Record<string, unknown>
}

// 影响说明的呈现：三级列表高亮「本次」，或只写一段文字。
export type Impact = { kind: 'tiers'; current: 'close_only' | 'instrument' | 'platform' } | { kind: 'text' }

export interface ActionSpec {
  id: ActionId
  operationId: OperationId | IamOperationId
  feature: FeatureId
  // 访问控制（IAM）操作：没有逐组结果，成功回执在 iam 字段里。
  iam?: boolean
  needsGroup: boolean
  needsInstrument: boolean
  needsIntent: boolean
  needsUser: boolean
  needsAccount: boolean
  needsFlags: boolean
  needsTier: boolean
  // 请求体带 version（提交时按当前时间定下）
  needsVersion: boolean
  // group 必须是具体组号（不接受 all）
  groupSpecific: boolean
  impact: Impact
  // 键入确认的固定词或对象名
  confirmWord(f: FormValues): string
  // 同一目标（未决请求按它挡住新表单）
  target(f: FormValues): string
  request(f: FormValues): BuiltRequest
}

const HALT_ALL = ENUM_VALUES['TradingHaltRequest.confirm'][0]
const LOOSEN = ENUM_VALUES['TradingResumeRequest.confirm'][0]
const CLOSE_SERVICE = ENUM_VALUES['ServiceCloseRequest.confirm'][0]

function build(operationId: OperationId | IamOperationId, body: Record<string, unknown>, pathArgs: Record<string, string> = {}): BuiltRequest {
  const info = operationId in IAM_OPERATIONS ? IAM_OPERATIONS[operationId as IamOperationId] : OPERATIONS[operationId as OperationId]
  let path: string = info.path
  for (const [k, v] of Object.entries(pathArgs)) path = path.replace(`{${k}}`, encodeURIComponent(v))
  return { operationId, method: info.method, path, pathArgs, body }
}

const base = (f: FormValues) => ({ ref: f.ref, reason: f.reason, group: f.group })

// ---- 访问控制（IAM）操作：表单内容在 payload 里 ----
const str = (f: FormValues, k: string): string => {
  const v = f.payload?.[k]
  return typeof v === 'string' ? v : ''
}
const strList = (f: FormValues, k: string): string[] => {
  const v = f.payload?.[k]
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []
}
const iamBase = {
  needsGroup: false,
  needsInstrument: false,
  needsIntent: false,
  needsUser: false,
  needsAccount: false,
  needsFlags: false,
  needsTier: false,
  needsVersion: false,
  groupSpecific: false,
  iam: true,
  impact: { kind: 'text' },
} as const
const sortedRoles = (f: FormValues): string[] => [...strList(f, 'roles')].sort()
const sourcesOf = (f: FormValues): string[] => parseSourcesText(str(f, 'sourcesText'))
const tiersOf = (f: FormValues): RoleBody['features'] => {
  const v = f.payload?.['features']
  // 后端只收 read／write（不可看＝不列出，tier none 会被 422 拒绝）
  return Array.isArray(v) ? (v as RoleBody['features']).filter((x) => x.tier !== 'none').map((x) => ({ id: x.id, tier: x.tier })) : []
}
const adminAct = (id: IamOperationId, feature: FeatureId, req: (f: FormValues) => BuiltRequest): ActionSpec => ({
  ...iamBase,
  id,
  operationId: id,
  feature,
  confirmWord: (f) => str(f, 'name'),
  target: (f) => `${id}:${str(f, 'name')}`,
  request: req,
})
const named = (f: FormValues) => ({ name: str(f, 'name') })
const IAM_ACTIONS: Record<IamOperationId, ActionSpec> = {
  createAdmin: adminAct('createAdmin', 'iam', (f) => build('createAdmin', { name: str(f, 'name'), roles: sortedRoles(f), allowed_sources: sourcesOf(f), note: str(f, 'note'), ref: f.ref, reason: f.reason } satisfies CreateAdminRequest)),
  setAdminRoles: adminAct('setAdminRoles', 'iam', (f) => build('setAdminRoles', { ...(f.payload?.['resetPassword'] === true ? { reset_password: true } : {}), roles: sortedRoles(f), allowed_sources: sourcesOf(f), ref: f.ref, reason: f.reason } satisfies SetAdminRolesRequest, named(f))),
  disableAdmin: adminAct('disableAdmin', 'iam', (f) => build('disableAdmin', { ref: f.ref, reason: f.reason } satisfies AdminSwitchRequest, named(f))),
  enableAdmin: adminAct('enableAdmin', 'iam', (f) => build('enableAdmin', { ref: f.ref, reason: f.reason } satisfies AdminSwitchRequest, named(f))),
  createRole: adminAct('createRole', 'iam', (f) => build('createRole', { name: str(f, 'name'), features: tiersOf(f), ref: f.ref, reason: f.reason } satisfies RoleBody)),
  updateRole: adminAct('updateRole', 'iam', (f) => build('updateRole', { name: str(f, 'name'), features: tiersOf(f), ref: f.ref, reason: f.reason } satisfies RoleBody, { role: str(f, 'name') })),
}

export const ACTIONS: Readonly<Record<ActionId, ActionSpec>> = {
  ...IAM_ACTIONS,
  ...WRITE_ACTIONS,
  haltAll: {
    id: 'haltAll',
    operationId: 'tradingHalt',
    feature: 'trade.stop',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'tiers', current: 'platform' },
    confirmWord: () => HALT_ALL,
    // 停止类的锁带上组号：某组的未决不挡别的组（重复发同一停止是按值幂等的，安全）；all 与单组互不挡，重叠部分按「可发」处理。
    target: (f) => `tradingHalt:all@${f.group}`,
    // scope=all 才带 HALT-ALL
    request: (f) => build('tradingHalt', { ...base(f), scope: 'all', confirm: HALT_ALL } satisfies TradingHaltRequest),
  },
  haltInstrument: {
    id: 'haltInstrument',
    operationId: 'tradingHalt',
    feature: 'trade.stop',
    needsGroup: true,
    needsInstrument: true,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'tiers', current: 'instrument' },
    confirmWord: (f) => f.instrument,
    target: (f) => `tradingHalt:${f.instrument}@${f.group}`,
    request: (f) => build('tradingHalt', { ...base(f), scope: 'instrument', instrument: f.instrument } satisfies TradingHaltRequest),
  },
  resumeAll: {
    id: 'resumeAll',
    operationId: 'tradingResume',
    feature: 'trade.resume',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.group,
    target: () => 'tradingResume:all',
    // 普通恢复不得带 confirm
    request: (f) => build('tradingResume', { ...base(f), scope: 'all' } satisfies TradingResumeRequest),
  },
  resumeInstrument: {
    id: 'resumeInstrument',
    operationId: 'tradingResume',
    feature: 'trade.resume',
    needsGroup: true,
    needsInstrument: true,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.instrument,
    target: (f) => `tradingResume:${f.instrument}`,
    request: (f) => build('tradingResume', { ...base(f), scope: 'instrument', instrument: f.instrument } satisfies TradingResumeRequest),
  },
  loosenToCloseOnly: {
    id: 'loosenToCloseOnly',
    operationId: 'tradingResume',
    feature: 'trade.resume',
    needsGroup: true,
    needsInstrument: true,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: () => LOOSEN,
    target: (f) => `tradingResume:${f.instrument}`,
    // 只有 to_close_only=true（且只能按合约）才带 LOOSEN-HALT
    request: (f) =>
      build('tradingResume', { ...base(f), scope: 'instrument', instrument: f.instrument, to_close_only: true, confirm: LOOSEN } satisfies TradingResumeRequest),
  },
  closeOnly: {
    id: 'closeOnly',
    operationId: 'tradingCloseOnly',
    feature: 'trade.stop',
    needsGroup: true,
    needsInstrument: true,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'tiers', current: 'close_only' },
    confirmWord: (f) => f.instrument,
    target: (f) => `tradingCloseOnly:${f.instrument}@${f.group}`,
    request: (f) => build('tradingCloseOnly', { ...base(f), instrument: f.instrument } satisfies TradingCloseOnlyRequest),
  },
  serviceClose: {
    id: 'serviceClose',
    operationId: 'serviceClose',
    feature: 'trade.stop',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: () => CLOSE_SERVICE,
    target: () => 'serviceClose',
    // service/close 永远带 CLOSE-SERVICE（单组也要）
    request: (f) => build('serviceClose', { ...base(f), confirm: CLOSE_SERVICE } satisfies ServiceCloseRequest),
  },
  serviceOpen: {
    id: 'serviceOpen',
    operationId: 'serviceOpen',
    feature: 'trade.resume',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.group,
    target: () => 'serviceOpen',
    request: (f) => build('serviceOpen', base(f) satisfies ServiceOpenRequest),
  },
  cancelPending: {
    id: 'cancelPending',
    operationId: 'cancelPending',
    feature: 'pending.cancel',
    needsGroup: false,
    needsInstrument: false,
    needsIntent: true,
    needsUser: false,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.intentId,
    target: (f) => `cancelPending:${f.intentId}`,
    request: (f) => build('cancelPending', { ref: f.ref, reason: f.reason } satisfies CancelRequest, { intent_id: f.intentId }),
  },
  freezeUser: {
    id: 'freezeUser',
    operationId: 'freezeUser',
    feature: 'user.freeze',
    needsGroup: false,
    needsInstrument: false,
    needsIntent: false,
    needsUser: true,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.user ?? '',
    target: (f) => `freezeUser:${f.user ?? ''}`,
    request: (f) => build('freezeUser', { ref: f.ref, reason: f.reason } satisfies FreezeUserRequest, { user: f.user ?? '' }),
  },
  unfreezeUser: {
    id: 'unfreezeUser',
    operationId: 'unfreezeUser',
    feature: 'user.freeze',
    needsGroup: false,
    needsInstrument: false,
    needsIntent: false,
    needsUser: true,
    needsAccount: false,
    needsFlags: false,
    needsTier: false,
    needsVersion: false,
    groupSpecific: false,
    impact: { kind: 'text' },
    confirmWord: (f) => f.user ?? '',
    target: (f) => `unfreezeUser:${f.user ?? ''}`,
    request: (f) => build('unfreezeUser', { ref: f.ref, reason: f.reason } satisfies UnfreezeUserRequest, { user: f.user ?? '' }),
  },
  setAccountStatus: {
    id: 'setAccountStatus',
    operationId: 'setAccountStatus',
    feature: 'account.restrict',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: true,
    needsFlags: true,
    needsTier: false,
    needsVersion: true,
    groupSpecific: true,
    impact: { kind: 'text' },
    confirmWord: (f) => f.account ?? '',
    target: (f) => `setAccountStatus:${f.account ?? ''}`,
    // 整组替换：flags=[] 是清除。version 是字符串（毫秒 Unix 时间），不经 Number。
    request: (f) => build('setAccountStatus', { ...base(f), flags: [...(f.flags ?? [])] as StatusRequest['flags'], version: f.version ?? '' } satisfies StatusRequest, { account: f.account ?? '' }),
  },
  setAccountDisposition: {
    id: 'setAccountDisposition',
    operationId: 'setAccountDisposition',
    feature: 'account.restrict',
    needsGroup: true,
    needsInstrument: false,
    needsIntent: false,
    needsUser: false,
    needsAccount: true,
    needsFlags: false,
    needsTier: true,
    needsVersion: true,
    groupSpecific: true,
    impact: { kind: 'text' },
    confirmWord: (f) => f.account ?? '',
    target: (f) => `setAccountDisposition:${f.account ?? ''}`,
    request: (f) => build('setAccountDisposition', { ...base(f), tier: f.tier as DispositionRequest['tier'], version: f.version ?? '' } satisfies DispositionRequest, { account: f.account ?? '' }),
  },
}

// 把一个请求原样发给 api（新请求与「用原键原体重放」共用）。写请求不自动重发：每次调用只发一次。
// 解冻的响应体是独立的 {user, frozen, ref}：归一成没有逐组结果的写结果，原体放在 unfreeze 里。
export interface SentResponse extends WriteResponse {
  unfreeze?: UnfreezeUserResponse
  // 系统账户开通、资金请求结案：响应体是独立的，原体放在这里（results 为空）
  sysAccount?: SystemAccountResult
  fundsClose?: CloseFundsRequestResponse
  // 子系统暂停／继续：响应体独立（result ok／not_supported），results 为空
  subsystem?: SubsystemControlResponse
  // 手工平仓：响应体独立（applied／not_supported＋outcome），results 为空
  position?: PositionCloseResponse
  // 用户等级固定／取消固定：响应体独立（applied／not_supported＋tier／pinned），results 为空
  tier?: TierWriteResponse
  // 合约目录登记／上币／下币：响应体独立（applied／not_supported＋release_id、content_hash、adopted_by），results 为空
  catalog?: InstrumentWriteResponse
  matcherAdd?: MatcherAddResponse
  assetRegistration?: InstrumentAssetRegisterResponse
  // 合约更新推送的人工动作（重发、重新同步、清除暂存、对组重提、注销、裁决倒退）：响应体独立，results 为空
  pushAction?: InstrumentActionResponse
  iam?: IamWriteResponse
}

export async function sendRequest(api: AdminApi, req: BuiltRequest, idempotencyKey: string, signal?: AbortSignal, proof?: string): Promise<SentResponse> {
  const o = { idempotencyKey, ...(proof ? { proof } : {}), ...(signal ? { signal } : {}) }
  const b = req.body
  switch (req.operationId) {
    case 'tradingHalt':
      return api.tradingHalt(b as unknown as TradingHaltRequest, o)
    case 'tradingResume':
      return api.tradingResume(b as unknown as TradingResumeRequest, o)
    case 'tradingCloseOnly':
      return api.tradingCloseOnly(b as unknown as TradingCloseOnlyRequest, o)
    case 'serviceClose':
      return api.serviceClose(b as unknown as ServiceCloseRequest, o)
    case 'serviceOpen':
      return api.serviceOpen(b as unknown as ServiceOpenRequest, o)
    case 'cancelPending': {
      const id = req.pathArgs['intent_id'] ?? ''
      const r = await api.cancelPending(id, b as unknown as CancelRequest, o)
      // 取消的响应体是独立的：归一成只有一行 cancelled 的写结果，让结果展示走同一条路。
      return { replayed: false, derived_request_id: '', ref: String(b['ref'] ?? ''), audit_degraded: false, results: [{ group: '', intent_id: r.intent_id, outcome: r.state, attempts: '', elapsed_ms: '' }] }
    }
    case 'freezeUser':
      return api.freezeUser(req.pathArgs['user'] ?? '', b as unknown as FreezeUserRequest, o)
    case 'unfreezeUser': {
      const r = await api.unfreezeUser(req.pathArgs['user'] ?? '', b as unknown as UnfreezeUserRequest, o)
      return { replayed: false, derived_request_id: '', ref: r.ref, audit_degraded: false, results: [], unfreeze: r }
    }
    case 'setAccountStatus':
      return api.accountStatus(req.pathArgs['account'] ?? '', b as unknown as StatusRequest, o)
    case 'setAccountDisposition':
      return api.accountDisposition(req.pathArgs['account'] ?? '', b as unknown as DispositionRequest, o)
    case 'overrideMark':
      return api.overrideMark(b as unknown as MarkRequest, o)
    case 'setMark':
      return api.marks(b as unknown as MarkRequest, o)
    case 'setSettlementPrice':
      return api.settlementPrice(b as unknown as SettlementPriceRequest, o)
    case 'adjustAccount':
      return api.ledgerAdjust(b as unknown as AdjustRequest, o)
    case 'adjustInsuranceFund':
      return api.insuranceAdjust(b as unknown as InsuranceAdjustRequest, o)
    case 'releaseRestrictedFunds':
      return api.releaseRestricted(b as unknown as ReleaseRestrictedRequest, o)
    case 'closeFundsRequest': {
      const r = await api.closeFundsRequest(b as unknown as CloseFundsRequestRequest, o)
      return { replayed: false, derived_request_id: '', ref: r.ref, audit_degraded: false, results: [], fundsClose: r }
    }
    case 'openSystemAccount': {
      const r = await api.systemAccountOpen(b as unknown as SystemAccountOpenRequest, o)
      return { replayed: false, derived_request_id: '', ref: String(b['ref'] ?? ''), audit_degraded: false, results: [], sysAccount: r }
    }
    case 'closePosition': {
      const r = await api.closePosition(req.pathArgs['account'] ?? '', b as unknown as PositionCloseRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], position: r }
    }
    case 'retryLiquidation':
      return api.retryLiquidation(req.pathArgs['account'] ?? '', b as unknown as LiquidationRetryRequest, o)
    case 'pinAccountTier': {
      const r = await api.pinAccountTier(req.pathArgs['account'] ?? '', b as unknown as TierPinRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], tier: r }
    }
    case 'unpinAccountTier': {
      const r = await api.unpinAccountTier(req.pathArgs['account'] ?? '', b as unknown as TierUnpinRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], tier: r }
    }
    case 'bootstrapInstruments': {
      const r = await api.bootstrapInstruments(b as unknown as InstrumentBootstrapRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'registerInstrumentAsset': {
      const r = await api.registerInstrumentAsset(b as unknown as InstrumentAssetRegisterRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], assetRegistration: r }
    }
    case 'registerInstrument': {
      const r = await api.registerInstrument(b as unknown as InstrumentRegisterRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'listInstrument': {
      const r = await api.listInstrument(req.pathArgs['symbol'] ?? '', b as unknown as InstrumentListRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'updateInstrument': {
      const r = await api.updateInstrument(req.pathArgs['symbol'] ?? '', b as unknown as InstrumentUpdateRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'updateInstrumentRisk': {
      const r = await api.updateInstrumentRisk(req.pathArgs['symbol'] ?? '', b as unknown as InstrumentRiskUpdateRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'delistInstrument': {
      const r = await api.delistInstrument(req.pathArgs['symbol'] ?? '', b as unknown as InstrumentDelistRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], catalog: r }
    }
    case 'addMatcherInstrument': {
      const r = await api.addMatcherInstrument(b as unknown as MatcherAddRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], matcherAdd: r }
    }
    case 'resendInstrumentEndpoint':
    case 'resyncInstrumentEndpoint':
    case 'clearInstrumentEndpointStaged': {
      const body = b as unknown as InstrumentActionRequest
      const name = req.pathArgs['name'] ?? ''
      const r =
        req.operationId === 'resendInstrumentEndpoint'
          ? await api.resendInstrumentEndpoint(name, body, o)
          : req.operationId === 'resyncInstrumentEndpoint'
            ? await api.resyncInstrumentEndpoint(name, body, o)
            : await api.clearInstrumentEndpointStaged(name, body, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], pushAction: r }
    }
    case 'resubmitInstrumentGroup': {
      const r = await api.resubmitInstrumentGroup(req.pathArgs['group'] ?? '', b as unknown as InstrumentActionRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], pushAction: r }
    }
    case 'deregisterInstrumentEndpoint': {
      const r = await api.deregisterInstrumentEndpoint(req.pathArgs['name'] ?? '', b as unknown as InstrumentDeregisterRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], pushAction: r }
    }
    case 'adjudicateAuthorityRegression': {
      const r = await api.adjudicateAuthorityRegression(b as unknown as InstrumentAdjudicateRequest, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], pushAction: r }
    }
    case 'pauseSubsystem':
    case 'resumeSubsystem': {
      const id = req.pathArgs['id'] ?? ''
      const body = b as unknown as SubsystemControlRequest
      const r = req.operationId === 'pauseSubsystem' ? await api.pauseSubsystem(id, body, o) : await api.resumeSubsystem(id, body, o)
      return { replayed: r.replayed, derived_request_id: r.derived_request_id, ref: r.ref, audit_degraded: false, results: [], subsystem: r }
    }
    case 'createAdmin':
      return iamResp(await useIamApi().createAdmin(b as unknown as CreateAdminRequest, o))
    case 'setAdminRoles':
      return iamResp(await useIamApi().setAdminRoles(req.pathArgs['name'] ?? '', b as unknown as SetAdminRolesRequest, o))
    case 'disableAdmin':
      return iamResp(await useIamApi().disableAdmin(req.pathArgs['name'] ?? '', b as unknown as AdminSwitchRequest, o))
    case 'enableAdmin':
      return iamResp(await useIamApi().enableAdmin(req.pathArgs['name'] ?? '', b as unknown as AdminSwitchRequest, o))
    case 'createRole':
      return iamResp(await useIamApi().createRole(b as unknown as RoleBody, o))
    case 'updateRole':
      return iamResp(await useIamApi().updateRole(req.pathArgs['role'] ?? '', b as unknown as RoleBody, o))
    default:
      throw new Error(`operation not supported by the danger flow yet: ${req.operationId}`)
  }
}

// IAM 的响应体是独立的：归一成没有逐组结果的写结果，原体放在 iam 里（令牌只在这里一次）。
function iamResp(r: IamWriteResponse): SentResponse {
  return { replayed: r.replayed, derived_request_id: '', ref: r.ref, audit_degraded: r.audit_degraded, results: [], iam: r }
}
