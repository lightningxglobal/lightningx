import {
  OPERATIONS,
  type AdjustRequest,
  type CloseFundsRequestRequest,
  type InsuranceAdjustRequest,
  ENUM_VALUES,
  type InstrumentActionRequest,
  type InstrumentAssetRegisterRequest,
  type InstrumentAdjudicateRequest,
  type InstrumentDelistRequest,
  type InstrumentDeregisterRequest,
  type InstrumentListRequest,
  type InstrumentRegisterRequest,
  type InstrumentRiskUpdateRequest,
  type InstrumentUpdateRequest,
  type LiquidationRetryRequest,
  type MarkRequest,
  type MatcherAddRequest,
  type OperationId,
  type PositionCloseRequest,
  type ReleaseRestrictedRequest,
  type SettlementPriceRequest,
  type SubsystemControlRequest,
  type TierPinRequest,
  type TierUnpinRequest,
  type SystemAccountOpenRequest,
} from '../../api/generated/adminApi.ts'
import type { ActionSpec, BuiltRequest, FormValues } from './actions.ts'
import { buildInstrument, scaleOf } from '../instruments/listForm.ts'
import { buildRisk } from '../instruments/riskForm.ts'
import { buildFundingSection } from '../instruments/riskEdit.ts'
import { BOOTSTRAP_CONFIRM, parseBootstrapContent } from '../instruments/bootstrapForm.ts'
import { buildChanges, statesOfPayload } from '../instruments/updateForm.ts'
import { sysAcctKey } from './writeChecks.ts'

// 价格与结算、资金、系统账户页的危险操作声明（与 actions.ts 的 ACTIONS 合并）。
// 单独成文件是为了避免与 actions.ts 循环引用：这里只引用它的类型。表单内容放在 form.payload 里（同访问控制页）。

export const WRITE_ACTION_IDS = ['setMark', 'overrideMark', 'setSettlement', 'adjustLedger', 'adjustInsurance', 'releaseRestricted', 'closeFundsRequest', 'openSystemAccount', 'pauseSubsystem', 'resumeSubsystem', 'closePosition', 'retryLiquidation', 'pinTier', 'unpinTier', 'bootstrapCatalog', 'registerInstrumentAsset', 'registerInstrument', 'listInstrument', 'updateInstrument', 'updateInstrumentRisk', 'delistInstrument', 'addMatcherInstrument', 'resendEndpoint', 'resyncEndpoint', 'clearStagedEndpoint', 'resubmitGroup', 'deregisterEndpoint', 'adjudicateRegression'] as const
export type WriteActionId = (typeof WRITE_ACTION_IDS)[number]

const pstr = (f: FormValues, k: string): string => {
  const v = f.payload?.[k]
  return typeof v === 'string' ? v : ''
}

function build(operationId: OperationId, body: Record<string, unknown>, pathArgs: Record<string, string> = {}): BuiltRequest {
  let path: string = OPERATIONS[operationId].path
  for (const [k, v] of Object.entries(pathArgs)) path = path.replace(`{${k}}`, encodeURIComponent(v))
  return { operationId, method: OPERATIONS[operationId].method, path, pathArgs, body }
}

export function matcherInstrumentId(f: FormValues): number | null {
  const id = pstr(f, 'public_id') || pstr(f, 'instrument_id')
  return /^[1-9][0-9]{0,9}$/.test(id) && BigInt(id) <= 4294967295n ? JSON.parse(id) as number : null
}

const matcherConfirm = (f: FormValues): string => {
  const id = matcherInstrumentId(f)
  return id === null ? '' : `${f.instrument}:${id}`
}

const none = {
  needsGroup: false,
  needsInstrument: false,
  needsIntent: false,
  needsUser: false,
  needsAccount: false,
  needsFlags: false,
  needsTier: false,
  needsVersion: false,
  groupSpecific: false,
  impact: { kind: 'text' },
} as const

// 裁决权威倒退的确认串（后端 confirm 的唯一取值，来自生成枚举，不手写）
export const ADJUDICATE_CONFIRM = ENUM_VALUES['InstrumentAdjudicateRequest.confirm'][0]

const base = (f: FormValues) => ({ ref: f.ref, reason: f.reason, group: f.group })

export const closeConfirmWord = (f: FormValues): string => `${f.account ?? ''}:${f.instrument}`

// 系统账户表单的五个字段（payload 里）。
export function sysFields(f: FormValues) {
  return { kind: pstr(f, 'kind'), purpose: pstr(f, 'purpose'), riskGroup: pstr(f, 'risk_group'), label: pstr(f, 'label'), seq: pstr(f, 'seq') || '1' }
}

export const WRITE_ACTIONS: Readonly<Record<WriteActionId, ActionSpec>> = {
  addMatcherInstrument: {
    ...none,
    id: 'addMatcherInstrument',
    operationId: 'addMatcherInstrument',
    feature: 'instrument.manage',
    confirmWord: matcherConfirm,
    target: (f) => `addMatcherInstrument:${f.instrument}`,
    request: (f) => build('addMatcherInstrument', {
      ref: f.ref,
      reason: f.reason,
      confirm: matcherConfirm(f),
      instance: typeof f.payload?.['instance'] === 'number' ? f.payload['instance'] : 0,
      instrument_id: matcherInstrumentId(f) ?? 0,
    } satisfies MatcherAddRequest),
  },
  setMark: {
    ...none,
    id: 'setMark',
    operationId: 'setMark',
    feature: 'mark',
    needsGroup: true,
    needsInstrument: true,
    // version 在提交新请求时按当时的时间定下（同限制标志）；后端据此判过期（6006 stale_version）
    needsVersion: true,
    confirmWord: (f) => f.instrument,
    target: (f) => `setMark:${f.instrument}@${f.group}`,
    request: (f) => build('setMark', { ...base(f), symbol: f.instrument, price: pstr(f, 'price'), version: f.version ?? '' } satisfies MarkRequest),
  },
  overrideMark: {
    ...none,
    id: 'overrideMark',
    operationId: 'overrideMark',
    feature: 'mark.override',
    needsGroup: true,
    needsInstrument: true,
    needsVersion: true,
    confirmWord: (f) => f.instrument,
    target: (f) => `overrideMark:${f.instrument}@${f.group}`,
    request: (f) => build('overrideMark', { ...base(f), symbol: f.instrument, price: pstr(f, 'price'), version: f.version ?? '' } satisfies MarkRequest),
  },
  setSettlement: {
    ...none,
    id: 'setSettlement',
    operationId: 'setSettlementPrice',
    feature: 'settlement',
    needsGroup: true,
    needsInstrument: true,
    confirmWord: (f) => f.instrument,
    target: (f) => `setSettlementPrice:${f.instrument}@${f.group}`,
    request: (f) => build('setSettlementPrice', { ...base(f), symbol: f.instrument, price: pstr(f, 'price') } satisfies SettlementPriceRequest),
  },
  adjustLedger: {
    ...none,
    id: 'adjustLedger',
    operationId: 'adjustAccount',
    feature: 'funds.adjust',
    needsGroup: true,
    groupSpecific: true,
    needsAccount: true,
    confirmWord: (f) => f.account ?? '',
    // 调账的意图资源是请求号本身：后一笔永远不会顶替前一笔，所以目标不含金额；同账户同资产有未决请求时先核对再提
    target: (f) => `adjustAccount:${f.account ?? ''}:${pstr(f, 'asset')}:${pstr(f, 'bucket')}`,
    request: (f) =>
      build('adjustAccount', { ...base(f), account: f.account ?? '', asset: pstr(f, 'asset'), bucket: pstr(f, 'bucket'), amount: pstr(f, 'amount') } as AdjustRequest as unknown as Record<string, unknown>),
  },
  adjustInsurance: {
    ...none,
    id: 'adjustInsurance',
    operationId: 'adjustInsuranceFund',
    feature: 'funds.adjust',
    needsGroup: true,
    groupSpecific: true,
    confirmWord: (f) => pstr(f, 'asset'),
    target: (f) => `adjustInsuranceFund:${f.group}:${pstr(f, 'asset')}`,
    request: (f) => build('adjustInsuranceFund', { ...base(f), asset: pstr(f, 'asset'), amount: pstr(f, 'amount') } satisfies InsuranceAdjustRequest),
  },
  releaseRestricted: {
    ...none,
    id: 'releaseRestricted',
    operationId: 'releaseRestrictedFunds',
    feature: 'funds.release',
    needsGroup: true,
    groupSpecific: true,
    needsAccount: true,
    confirmWord: (f) => f.account ?? '',
    target: (f) => `releaseRestrictedFunds:${f.account ?? ''}:${pstr(f, 'asset')}`,
    request: (f) => build('releaseRestrictedFunds', { ...base(f), account: f.account ?? '', asset: pstr(f, 'asset'), amount: pstr(f, 'amount') } satisfies ReleaseRestrictedRequest),
  },
  closeFundsRequest: {
    ...none,
    id: 'closeFundsRequest',
    operationId: 'closeFundsRequest',
    feature: 'funds.close',
    needsGroup: true,
    groupSpecific: true,
    confirmWord: (f) => pstr(f, 'request_id'),
    target: (f) => `closeFundsRequest:${f.group}:${pstr(f, 'request_id')}`,
    // account 是可选的限定；空串不发（多余字段会被严格 JSON 拒）
    request: (f) =>
      build('closeFundsRequest', { ...base(f), request_id: pstr(f, 'request_id'), ...(pstr(f, 'account') !== '' ? { account: pstr(f, 'account') } : {}) } satisfies CloseFundsRequestRequest),
  },
  openSystemAccount: {
    ...none,
    id: 'openSystemAccount',
    operationId: 'openSystemAccount',
    feature: 'sysacct',
    confirmWord: (f) => sysFields(f).label.trim(),
    // 同一确定性键＝同一目标：未决时不得换序号以外的方式重提
    target: (f) => `openSystemAccount:${sysAcctKey(sysFields(f))}`,
    request: (f) => {
      const s = sysFields(f)
      // risk_group 是 JSON 数（u16，已校验 ≤ 65535）；不是价量，这里用 JSON.parse 取数，不经 Number。
      const rg: number = /^[1-9][0-9]{0,4}$/.test(s.riskGroup) ? (JSON.parse(s.riskGroup) as number) : 0
      return build('openSystemAccount', { ref: f.ref, reason: f.reason, kind: s.kind, purpose: s.purpose.trim(), risk_group: rg, label: s.label.trim() } as SystemAccountOpenRequest as unknown as Record<string, unknown>)
    },
  },
  // 手工平仓：向市场发一张只减仓 IOC，真实成交价、尽力一次，部分成交是 200（契约 7a，2026-11-24 语义）。合约号放 form.instrument（十进制 ID，不是符号），数量放 payload.qty（"all" 或十进制）。
  // 键入确认＝账户号:合约号；目标含组号与合约，同一持仓有未决请求时不得重提。
  closePosition: {
    ...none,
    id: 'closePosition',
    operationId: 'closePosition',
    feature: 'position.close',
    needsGroup: true,
    groupSpecific: true,
    needsAccount: true,
    confirmWord: (f) => closeConfirmWord(f),
    target: (f) => `closePosition:${f.account ?? ''}:${f.instrument}@${f.group}`,
    request: (f) => build('closePosition', { ...base(f), instrument: f.instrument, qty: pstr(f, 'qty') } satisfies PositionCloseRequest, { account: f.account ?? '' }),
  },
  // 强平重试（契约 7）：清除风控里该账户该池强平的「卡住」标记。账户、组、合约取自强平清单那一行（合约 0＝全仓池，十进制字符串）。
  // 键入确认＝账户号:合约；风控说该池没有在册强平（unknown_request）是终局，不重试。
  retryLiquidation: {
    ...none,
    id: 'retryLiquidation',
    operationId: 'retryLiquidation',
    feature: 'account.restrict',
    needsGroup: true,
    groupSpecific: true,
    needsAccount: true,
    confirmWord: (f) => `${f.account ?? ''}:${f.instrument}`,
    target: (f) => `retryLiquidation:${f.account ?? ''}:${f.instrument}@${f.group}`,
    request: (f) => build('retryLiquidation', { ...base(f), instrument: f.instrument } satisfies LiquidationRetryRequest, { account: f.account ?? '' }),
  },
  // 用户等级固定／取消固定（契约 4）：账户号放 form.account，目标等级放 payload.tier（0..15 的十进制整数字符串，不经 Number）。
  // 键入确认＝账户号；两个动作同一目标（同一账户有未决请求时都不得重提）。请求体不带风控组。
  pinTier: {
    ...none,
    id: 'pinTier',
    operationId: 'pinAccountTier',
    feature: 'tier.pin',
    needsAccount: true,
    confirmWord: (f) => f.account ?? '',
    target: (f) => `tier:${f.account ?? ''}`,
    request: (f) => build('pinAccountTier', { ref: f.ref, reason: f.reason, tier: pstr(f, 'tier') } satisfies TierPinRequest, { account: f.account ?? '' }),
  },
  unpinTier: {
    ...none,
    id: 'unpinTier',
    operationId: 'unpinAccountTier',
    feature: 'tier.pin',
    needsAccount: true,
    confirmWord: (f) => f.account ?? '',
    target: (f) => `tier:${f.account ?? ''}`,
    request: (f) => build('unpinAccountTier', { ref: f.ref, reason: f.reason } satisfies TierUnpinRequest, { account: f.account ?? '' }),
  },
  // 合约目录登记／上币／下币（契约 5）：先登记（只写参数、不开放交易），再单独上币；合约名与表单内容在 payload；键入确认＝合约名。
  // 同一合约的三个动作同一目标（未决时都不得重提）。发布不等于生效：成功回执的 adopted_by 另行展示。请求体不带风控组。
  // 初始化合约目录：目录库没有任何 release 时的一次性操作；内容（资产与首批合约的 JSON）在 payload.content；键入确认是固定词。
  bootstrapCatalog: {
    ...none,
    id: 'bootstrapCatalog',
    operationId: 'bootstrapInstruments',
    feature: 'instrument.manage',
    confirmWord: () => BOOTSTRAP_CONFIRM,
    target: () => 'catalog:bootstrap',
    request: (f) => {
      const c = parseBootstrapContent(pstr(f, 'content')) ?? { assets: [], instruments: [], account_limits: {} }
      return build('bootstrapInstruments', { ref: f.ref, reason: f.reason, assets: c.assets, instruments: c.instruments, account_limits: c.account_limits } satisfies Record<string, unknown>, {})
    },
  },
  registerInstrumentAsset: {
    ...none,
    id: 'registerInstrumentAsset',
    operationId: 'registerInstrumentAsset',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'code'),
    target: (f) => `asset:${pstr(f, 'code')}`,
    request: (f) => build('registerInstrumentAsset', { ref: f.ref, reason: f.reason, code: pstr(f, 'code'), amount_scale: scaleOf(pstr(f, 'amount_scale')) ?? NaN } satisfies InstrumentAssetRegisterRequest),
  },
  registerInstrument: {
    ...none,
    id: 'registerInstrument',
    operationId: 'registerInstrument',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'symbol'),
    target: (f) => `instrument:${pstr(f, 'symbol')}`,
    request: (f) => build('registerInstrument', { ref: f.ref, reason: f.reason, instrument: buildInstrument(f.payload ?? {}) as InstrumentRegisterRequest['instrument'] } satisfies InstrumentRegisterRequest, {}),
  },
  listInstrument: {
    ...none,
    id: 'listInstrument',
    operationId: 'listInstrument',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'symbol'),
    target: (f) => `instrument:${pstr(f, 'symbol')}`,
    request: (f) => build('listInstrument', { ref: f.ref, reason: f.reason, risk: buildRisk(f.payload) } satisfies InstrumentListRequest, { symbol: pstr(f, 'symbol') }),
  },
  updateInstrument: {
    ...none,
    id: 'updateInstrument',
    operationId: 'updateInstrument',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'symbol'),
    target: (f) => `instrument:${pstr(f, 'symbol')}`,
    request: (f) => build('updateInstrument', { ref: f.ref, reason: f.reason, base_revision: pstr(f, 'revision'), changes: buildChanges(statesOfPayload(f.payload ?? {})) } satisfies InstrumentUpdateRequest, { symbol: pstr(f, 'symbol') }),
  },
  // 修改已上币合约的资金费：同一合约与「修改参数」同一目标（未决时都不得重提）；请求体只有资金费四项。
  updateInstrumentRisk: {
    ...none,
    id: 'updateInstrumentRisk',
    operationId: 'updateInstrumentRisk',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'symbol'),
    target: (f) => `instrument:${pstr(f, 'symbol')}`,
    request: (f) => build('updateInstrumentRisk', { ref: f.ref, reason: f.reason, base_revision: pstr(f, 'revision'), funding: buildFundingSection(f.payload) } satisfies InstrumentRiskUpdateRequest, { symbol: pstr(f, 'symbol') }),
  },
  delistInstrument: {
    ...none,
    id: 'delistInstrument',
    operationId: 'delistInstrument',
    feature: 'instrument.manage',
    confirmWord: (f) => pstr(f, 'symbol'),
    target: (f) => `instrument:${pstr(f, 'symbol')}`,
    request: (f) => build('delistInstrument', { ref: f.ref, reason: f.reason, mode: pstr(f, 'mode') } satisfies InstrumentDelistRequest, { symbol: pstr(f, 'symbol') }),
  },
  // 合约更新推送的人工动作（instrument.endpoints，契约 instrument-update-push 第 5 节）：端点名／集群组名／裁决内容在 payload；
  // 键入确认＝端点名（注销与另外四个动作）或固定确认串（裁决倒退）。同一端点的动作同一目标（未决时都不得重提）；裁决是全局的一个目标。
  // 这些动作都不改变端点「已采用什么」，只改变推送器接下来做什么或 adminapid 怎么看它。请求体不带风控组。
  resendEndpoint: {
    ...none,
    id: 'resendEndpoint',
    operationId: 'resendInstrumentEndpoint',
    feature: 'instrument.endpoints',
    confirmWord: (f) => pstr(f, 'endpoint'),
    target: (f) => `pushEndpoint:${pstr(f, 'endpoint')}`,
    request: (f) => build('resendInstrumentEndpoint', { ref: f.ref, reason: f.reason } satisfies InstrumentActionRequest, { name: pstr(f, 'endpoint') }),
  },
  resyncEndpoint: {
    ...none,
    id: 'resyncEndpoint',
    operationId: 'resyncInstrumentEndpoint',
    feature: 'instrument.endpoints',
    confirmWord: (f) => pstr(f, 'endpoint'),
    target: (f) => `pushEndpoint:${pstr(f, 'endpoint')}`,
    request: (f) => build('resyncInstrumentEndpoint', { ref: f.ref, reason: f.reason } satisfies InstrumentActionRequest, { name: pstr(f, 'endpoint') }),
  },
  clearStagedEndpoint: {
    ...none,
    id: 'clearStagedEndpoint',
    operationId: 'clearInstrumentEndpointStaged',
    feature: 'instrument.endpoints',
    confirmWord: (f) => pstr(f, 'endpoint'),
    target: (f) => `pushEndpoint:${pstr(f, 'endpoint')}`,
    request: (f) => build('clearInstrumentEndpointStaged', { ref: f.ref, reason: f.reason } satisfies InstrumentActionRequest, { name: pstr(f, 'endpoint') }),
  },
  resubmitGroup: {
    ...none,
    id: 'resubmitGroup',
    operationId: 'resubmitInstrumentGroup',
    feature: 'instrument.endpoints',
    confirmWord: (f) => pstr(f, 'cluster_group'),
    target: (f) => `pushGroup:${pstr(f, 'cluster_group')}`,
    request: (f) => build('resubmitInstrumentGroup', { ref: f.ref, reason: f.reason } satisfies InstrumentActionRequest, { group: pstr(f, 'cluster_group') }),
  },
  deregisterEndpoint: {
    ...none,
    id: 'deregisterEndpoint',
    operationId: 'deregisterInstrumentEndpoint',
    feature: 'instrument.endpoints',
    confirmWord: (f) => pstr(f, 'endpoint'),
    target: (f) => `pushEndpoint:${pstr(f, 'endpoint')}`,
    // 后端的 confirm 就是端点名：与键入确认同一个词（键入确认是前端护栏，body.confirm 是后端的）
    request: (f) => build('deregisterInstrumentEndpoint', { ref: f.ref, reason: f.reason, confirm: pstr(f, 'endpoint') } satisfies InstrumentDeregisterRequest, { name: pstr(f, 'endpoint') }),
  },
  adjudicateRegression: {
    ...none,
    id: 'adjudicateRegression',
    operationId: 'adjudicateAuthorityRegression',
    feature: 'instrument.endpoints',
    confirmWord: () => ADJUDICATE_CONFIRM,
    target: () => 'pushRegression',
    request: (f) => {
      const note = pstr(f, 'note')
      return build('adjudicateAuthorityRegression', { ref: f.ref, reason: f.reason, action: pstr(f, 'action') as InstrumentAdjudicateRequest['action'], ...(note === '' ? {} : { note }), confirm: ADJUDICATE_CONFIRM } satisfies InstrumentAdjudicateRequest)
    },
  },
  // 子系统进程工作线程的暂停／继续（不是交易暂停）：目标子系统编号在 payload.id；键入确认的词就是该编号。
  // 目标不分动作：同一子系统有未决（结果未知）的暂停时，不得再开继续，先重放核对。
  pauseSubsystem: {
    ...none,
    id: 'pauseSubsystem',
    operationId: 'pauseSubsystem',
    feature: 'trade.stop',
    confirmWord: (f) => pstr(f, 'id'),
    target: (f) => `subsystem:${pstr(f, 'id')}`,
    request: (f) => build('pauseSubsystem', { ref: f.ref, reason: f.reason } satisfies SubsystemControlRequest, { id: pstr(f, 'id') }),
  },
  resumeSubsystem: {
    ...none,
    id: 'resumeSubsystem',
    operationId: 'resumeSubsystem',
    feature: 'trade.resume',
    confirmWord: (f) => pstr(f, 'id'),
    target: (f) => `subsystem:${pstr(f, 'id')}`,
    request: (f) => build('resumeSubsystem', { ref: f.ref, reason: f.reason } satisfies SubsystemControlRequest, { id: pstr(f, 'id') }),
  },
}
