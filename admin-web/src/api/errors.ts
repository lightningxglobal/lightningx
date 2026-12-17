import { ApiError, BadResponseError, UnreachableError } from './client.ts'
import { ENUM_VALUES, OPERATIONS, type GroupOutcome, type GroupResult, type OperationId } from './generated/adminApi.ts'
import { ERR_IAM_RULE, isIamOperation, type IamOperationId } from './iam.ts'

// 错误映射（docs/specs/admin-web.md §7.1／§7.2）：纯函数，不碰网络、不碰存储。
// 判别只用错误码、HTTP 状态、`reason` 与 `data` 的形状；`err_msg` 只用于展示，
// 唯一例外是 6006 里「需要第二名操作员」与「提案已批准」同路由同码，只能看 err_msg 区分（见 sixThousandSix）。

// i18n 键：adminErrors.<kind>。
export const ADMIN_ERROR_KINDS = [
  'auth_failed', // 2013：同一句话，登录页只区分「认证失败／后台不可达」
  'forbidden', // 2014
  'rate_limited', // 3014
  'key_conflict', // 6002：同键异体
  'key_busy', // 6003：双击，上一次仍在处理
  'override_pending',
  'mark_override_not_configured',
  'stale_version', // 6006：marks／status／disposition
  'cancel_terminal', // 6006：取消已终态
  'close_refused', // 6006：资金请求不可结案
  'conflict', // 6006 其余
  'freeze_stale_unknown', // 冻结路由的 6006：Freeze() 之后才发意图，身份可能已冻结
  'iam_state_unknown', // IAM 写的 9001：commit 结果可能不确定，状态未知，同键重试可收口
  'iam_rule', // 6014：IAM 规则拒绝（最后一个超管、自己改自己、角色占用、互斥…），本次没有执行
  'invalid_params', // 1001／422
  'not_found', // 1017
  'partial_pending', // 9006：部分组未确认
  'all_unreachable', // 9001 且带逐组结果，或 reason=all_unreachable：待生效，后台重发
  'audit_degraded', // 9001 首次：未发出
  'audit_degraded_replay', // 9001 重放：后端拒绝，原命令状态未知
  'approve_audit_unknown', // 批准路由的 audit_degraded（首次与重放）：先开通后写审计，账户可能已开通
  'idempotency_full', // 9001：未发出
  'unavailable', // 9001：未发出，可稍后重试
  'internal', // 9001：服务端内部错误，未发出
  'unknown_group', // 9001（非冻结路由）：状态未知
  'freeze_state_unknown', // 冻结路由上不带逐组结果的 9001：身份可能已冻结
  'freeze_failed', // 9001
  'unfreeze_failed', // 9001
  'provision_failed', // 9001：系统账户
  'subsystem_unknown', // 9001：子系统指令结果不明，子系统可能已执行；同键重试收口
  'position_refused', // 6006（或 422 account_not_found）：风控拒绝手工平仓，没有向市场下单；原因在 closeData.reason（部分成交是 200，不在这里）
  'liquidation_none', // 9006 failed:unknown_request：风控说该池没有在册强平，终局，没有可重试的东西
  'position_unknown', // 9001 force_close_unknown：手工平仓结果未知，可能已结算；同键重试收口
  'tier_refused', // 6006（或 422 account_not_found）：账户服务拒绝等级 pin／unpin，什么都没改；原因在 closeData.reason（原样，如 rejected）
  'tier_unknown', // 9001 tier_unknown：等级写结果未知，可能已处理；先重读等级，同键重试收口
  'catalog_refused', // 6006：合约目录拒绝登记／上币／下币（symbol_exists、symbol_not_found、invalid_instrument、not_registered、already_listed…），没有发布 release；原因在 closeData.reason
  'catalog_retirement_pending',
  'catalog_unknown', // 9001 catalog_unknown：目录写结果未知，可能已发布；先重读目录，同键重试收口
  'push_action_refused', // 6006（或 404 unknown_endpoint／unknown_group）：合约更新推送的人工动作被拒，什么都没改；原因词在 closeData.reason（封闭集合）
  'state_unknown', // 9001 其余（含未知 reason）
  'unreachable', // 网络失败
  'bad_response', // 非信封体
  'aborted', // 取消
  'unexpected', // 其余错误码
] as const
export type AdminErrorKind = (typeof ADMIN_ERROR_KINDS)[number]

// 写请求到底发没发出去：
// not_sent＝确定没有任何效果；pending＝待生效，后台重发；partial＝部分组确认；unknown＝不知道；none＝读请求，无副作用。
export type Effect = 'not_sent' | 'pending' | 'partial' | 'unknown' | 'none'

export interface Advice {
  // 稍后可以再试（读请求由刷新核心退避；写请求只能由操作员显式触发）。
  retryable: boolean
  // 可以用原键、原请求体重放来核对或重试。
  replaySameKey: boolean
  // 应换新键（并重走确认）。
  newKey: boolean
  // 应回读核对（intents／reconcile／state）。
  readBack: boolean
  // 需要人工处理。
  manual: boolean
}

export interface AdminErrorInfo {
  kind: AdminErrorKind
  i18nKey: string
  effect: Effect
  advice: Advice
  code?: number
  requestId?: string
  // 后端 reason 原样保留（可能是本前端不认识的值）；reasonKnown 说明它在生成枚举里。
  reason?: string
  reasonKnown?: boolean
  // 十进制字符串，不转数。
  retryAfterMs?: string
  groupResults?: GroupResult[]
  // 6003：仍在处理的请求号。
  busyRequestId?: string
  // 仅用于展示。
  errMsg?: string
  // 手工平仓与等级写的 data（[{name,value}] 摊成键值）：手工平仓只有 reason；等级写只有 reason。
  closeData?: Record<string, string>
}

export interface ErrorContext {
  operationId?: OperationId | IamOperationId
  // 这次请求本身是不是重放（用同一个键再发）。
  isReplay?: boolean
}

// IAM 的七个操作都是写；生成的 OPERATIONS 里没有它们（后端 ②③ 落地后由生成物替换）。
function isWriteOp(op: OperationId | IamOperationId | undefined): boolean {
  if (op === undefined) return false
  return isIamOperation(op) ? true : OPERATIONS[op].write
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

// 9001／9006 的逐组结果判据：data 是非空数组，且每个元素带 outcome 或 intent_id。
// 6003 的 data 也是数组，但元素是 {name,value}，不带这两个键，所以不能用「data 非空」当判据。
export function groupResultsOf(data: unknown): GroupResult[] | null {
  if (!Array.isArray(data) || data.length === 0) return null
  const ok = data.every((el) => isObj(el) && (typeof el['outcome'] === 'string' || typeof el['intent_id'] === 'string'))
  return ok ? (data as GroupResult[]) : null
}

function isKnownReason(r: string | undefined): boolean {
  return r !== undefined && (ENUM_VALUES['Error.reason'] as readonly string[]).includes(r)
}

const A = {
  none: { retryable: false, replaySameKey: false, newKey: false, readBack: false, manual: false },
} satisfies Record<string, Advice>
const adv = (o: Partial<Advice>): Advice => ({ ...A.none, ...o })

function info(kind: AdminErrorKind, effect: Effect, advice: Advice, extra: Partial<AdminErrorInfo> = {}): AdminErrorInfo {
  return { kind, i18nKey: `adminErrors.${kind}`, effect, advice, ...extra }
}

// 6006 同码多因：按路由区分，不看 err_msg。
function sixThousandSix(op: OperationId | IamOperationId | undefined): AdminErrorKind {
  switch (op) {
    case 'overrideMark':
    case 'setMark':
    case 'setAccountStatus':
    case 'setAccountDisposition':
      return 'stale_version'
    case 'cancelPending':
      return 'cancel_terminal'
    case 'closeFundsRequest':
      return 'close_refused'
    default:
      return 'conflict'
  }
}

const isTierOp = (op: OperationId | IamOperationId | undefined): boolean => op === 'pinAccountTier' || op === 'unpinAccountTier'

const isCatalogOp = (op: OperationId | IamOperationId | undefined): boolean => op === 'bootstrapInstruments' || op === 'registerInstrumentAsset' || op === 'registerInstrument' || op === 'listInstrument' || op === 'updateInstrument' || op === 'updateInstrumentRisk' || op === 'delistInstrument'

const isPushOp = (op: OperationId | IamOperationId | undefined): boolean =>
  op === 'resendInstrumentEndpoint' || op === 'resyncInstrumentEndpoint' || op === 'clearInstrumentEndpointStaged' || op === 'resubmitInstrumentGroup' || op === 'deregisterInstrumentEndpoint' || op === 'adjudicateAuthorityRegression'

// 手工平仓的 data：[{name,value}] → 键值。
function nameValues(data: unknown): Record<string, string> {
  const out: Record<string, string> = {}
  if (Array.isArray(data)) for (const el of data) if (isObj(el) && typeof el['name'] === 'string' && typeof el['value'] === 'string') out[el['name']] = el['value']
  return out
}

function nineThousandOne(e: ApiError, ctx: ErrorContext, base: Partial<AdminErrorInfo>): AdminErrorInfo {
  const groups = groupResultsOf(e.data)
  const reason = e.reason
  // 手工平仓的 force_close_unknown：风控没有可用回答，可能已结算。保守：不说「未发出」，同键重试收口，先核对持仓。
  if (ctx.operationId === 'closePosition' && reason === 'force_close_unknown') {
    return info('position_unknown', 'unknown', adv({ replaySameKey: true, retryable: true }), base)
  }
  // 等级 pin／unpin 的 tier_unknown：账户服务没有可用回答，可能已处理。保守：不说「未发出」，同键重试收口，先重读等级。
  if ((ctx.operationId === 'pinAccountTier' || ctx.operationId === 'unpinAccountTier') && reason === 'tier_unknown') {
    return info('tier_unknown', 'unknown', adv({ replaySameKey: true, retryable: true }), base)
  }
  // 合约目录上币／下币的 catalog_unknown：目录没有可用回答，release 可能已发布。保守：不说「未发出」，同键重试收口，先重读目录。
  if (ctx.operationId === 'delistInstrument' && reason === 'catalog_retirement_pending') {
    return info('catalog_retirement_pending', 'pending', adv({ replaySameKey: true, readBack: true, retryable: true }), base)
  }
  if (isCatalogOp(ctx.operationId) && reason === 'catalog_unknown') {
    return info('catalog_unknown', 'unknown', adv({ replaySameKey: true, retryable: true }), ctx.operationId === 'registerInstrumentAsset' ? { ...base, i18nKey: 'instruments.assets.registrationUnknown' } : base)
  }
  // 带逐组结果＝全组不可达：命令保持待生效、后台继续重发。绝不是「未发出」，绝不引导换键。
  if (groups) {
    return info('all_unreachable', 'pending', adv({ replaySameKey: true, readBack: true }), { ...base, groupResults: groups })
  }
  // 冻结路由：身份可能已冻结，而响应里无法区分冻结前后，所以凡不带逐组结果的 9001 一律保守。
  if (ctx.operationId === 'freezeUser') {
    // unknown_group：后端重放必然再得 unknown_group，不建议重放；只回读并人工处理。
    const stuck = reason === 'unknown_group'
    return info('freeze_state_unknown', 'unknown', adv({ replaySameKey: !stuck, readBack: true, manual: stuck }), base)
  }
  // 批准路由：后端现状是先 Provision、后写审计；审计片合入后会改序，但结果记录写失败只告警、响应不变，
  // 前端无法区分，所以无论后端版本一律保守：首次与重放都是「状态未知」。
  if (ctx.operationId === 'openSystemAccount' && reason === 'audit_degraded') {
    return info('approve_audit_unknown', 'unknown', adv({ readBack: true, manual: true }), base)
  }
  // IAM 写：审计降级＝未发出，但 commit 落盘结果不确定时也回 9001，前端无法区分：一律按「状态未知，同键重试可收口」。
  if (ctx.operationId !== undefined && isIamOperation(ctx.operationId)) {
    return info('iam_state_unknown', 'unknown', adv({ replaySameKey: true, readBack: true, retryable: true }), base)
  }
  switch (reason) {
    case 'mark_override_not_configured':
      return info('mark_override_not_configured', 'not_sent', adv({}), base)
    case 'audit_degraded':
      return ctx.isReplay
        ? info('audit_degraded_replay', 'unknown', adv({ readBack: true, manual: true }), base)
        : info('audit_degraded', 'not_sent', adv({ retryable: true, replaySameKey: true }), base)
    case 'idempotency_full':
      return info('idempotency_full', 'not_sent', adv({ retryable: true, replaySameKey: true }), base)
    case 'unavailable':
      return info('unavailable', 'not_sent', adv({ retryable: true, replaySameKey: true }), base)
    case 'internal':
      return info('internal', 'not_sent', adv({ retryable: true, replaySameKey: true }), base)
    // 只有冻结路由会产生 unknown_group，而冻结路由在上面已走保守分支；这里留给将来别的路由，今天走不到。
    case 'unknown_group':
      return info('unknown_group', 'unknown', adv({ readBack: true, manual: true }), base)
    case 'freeze_failed':
      return info('freeze_failed', 'unknown', adv({ replaySameKey: true, readBack: true }), base)
    case 'unfreeze_failed':
      return info('unfreeze_failed', 'unknown', adv({ replaySameKey: true, readBack: true }), base)
    case 'provision_failed':
      return info('provision_failed', 'unknown', adv({ retryable: true, readBack: true }), base)
    case 'subsystem_unknown':
      return info('subsystem_unknown', 'unknown', adv({ retryable: true, replaySameKey: true }), base)
    case 'all_unreachable':
      return info('all_unreachable', 'pending', adv({ replaySameKey: true, readBack: true }), base)
    default:
      // 没有 reason 或不认识的 reason：通用「状态未知」，不崩溃。
      return info('state_unknown', 'unknown', adv({ replaySameKey: true, readBack: true }), base)
  }
}

export function mapApiError(e: ApiError, ctx: ErrorContext = {}): AdminErrorInfo {
  return forRoute(mapApiErrorRaw(e, ctx), ctx)
}

function mapApiErrorRaw(e: ApiError, ctx: ErrorContext): AdminErrorInfo {
  const write = isWriteOp(ctx.operationId)
  const base: Partial<AdminErrorInfo> = {
    code: e.errCode,
    requestId: e.requestId,
    errMsg: e.errMsg,
    retryAfterMs: e.retryAfterMs,
    ...(e.reason !== undefined ? { reason: e.reason, reasonKnown: isKnownReason(e.reason) } : {}),
  }
  switch (e.errCode) {
    case 2013:
      return info('auth_failed', 'not_sent', adv({}), base)
    case 2014:
      return info('forbidden', 'not_sent', adv({}), base)
    case 3014:
      return info('rate_limited', 'not_sent', adv({ retryable: true, replaySameKey: true }), base)
    case 6002:
      return info('key_conflict', 'not_sent', adv({ newKey: true }), base)
    case ERR_IAM_RULE:
      // 规则拒绝：确定没有执行（与审计降级无关）。换内容再提交，不是重放。
      return info('iam_rule', 'not_sent', adv({ newKey: true }), base)
    case 6003: {
      const first = Array.isArray(e.data) ? e.data.find((x) => isObj(x) && x['name'] === 'request_id') : undefined
      const busy = isObj(first) && typeof first['value'] === 'string' ? { busyRequestId: first['value'] } : {}
      return info('key_busy', 'unknown', adv({ retryable: true, replaySameKey: true, readBack: true }), { ...base, ...busy })
    }
    case 6006: {
      if (ctx.operationId === 'setMark' && nameValues(e.data).reason === 'override_pending') return info('override_pending', 'not_sent', adv({ readBack: true }), base)
      if (ctx.operationId === 'closePosition') {
        const d = nameValues(e.data)
        return info('position_refused', 'not_sent', adv({}), { ...base, closeData: d })
      }
      if (isCatalogOp(ctx.operationId)) return info('catalog_refused', 'not_sent', adv({}), { ...base, ...(ctx.operationId === 'registerInstrumentAsset' ? { i18nKey: 'instruments.assets.registrationRefused' } : {}), closeData: nameValues(e.data) })
      if (isPushOp(ctx.operationId)) return info('push_action_refused', 'not_sent', adv({}), { ...base, closeData: nameValues(e.data) })
      if (isTierOp(ctx.operationId)) return info('tier_refused', 'not_sent', adv({}), { ...base, closeData: nameValues(e.data) })
      // 冻结在 Freeze() 之后才发意图，newerVersionPending 可在身份已冻结后回 6006：不是「未发出」。
      if (ctx.operationId === 'freezeUser') return info('freeze_stale_unknown', 'unknown', adv({ replaySameKey: true, readBack: true }), base)
      const kind = sixThousandSix(ctx.operationId)
      // 过期版本：重新读取后走新表单重提，不引导「换新键」（新表单自然换键）。
      const retry = kind === 'stale_version' ? adv({ readBack: true }) : adv({ readBack: kind === 'cancel_terminal' || kind === 'close_refused' })
      return info(kind, 'not_sent', retry, base)
    }
    case 9006: {
      const groups = groupResultsOf(e.data)
      // 强平重试：风控拒绝「没有在册强平」（failed:unknown_request）是终局，不是故障；不建议重放，先刷新清单。
      if (ctx.operationId === 'retryLiquidation' && groups && groups.every((g) => g.outcome === 'failed' && g.reason === 'unknown_request')) {
        return info('liquidation_none', 'not_sent', adv({}), { ...base, groupResults: groups })
      }
      return info('partial_pending', 'partial', adv({ replaySameKey: true, readBack: true }), { ...base, ...(groups ? { groupResults: groups } : {}) })
    }
    case 9001:
      return nineThousandOne(e, ctx, base)
    case 1017:
      // 推送的人工动作：端点或集群组不在期望集合里（data.reason 是 unknown_endpoint／unknown_group），没有记录任何东西
      if (isPushOp(ctx.operationId)) return info('push_action_refused', 'not_sent', adv({}), { ...base, closeData: nameValues(e.data) })
      return info('not_found', 'not_sent', adv({}), base)
    case 1001:
      // 手工平仓：风控报账户不存在（422/1001，data.reason），具名展示
      if (ctx.operationId === 'closePosition' && nameValues(e.data)['reason'] === 'account_not_found') {
        return info('position_refused', 'not_sent', adv({}), { ...base, closeData: nameValues(e.data) })
      }
      if (isTierOp(ctx.operationId) && nameValues(e.data)['reason'] === 'account_not_found') {
        return info('tier_refused', 'not_sent', adv({}), { ...base, closeData: nameValues(e.data) })
      }
      return info('invalid_params', 'not_sent', adv({}), base)
    default:
      if (e.status === 422) return info('invalid_params', 'not_sent', adv({}), base)
      return info('unexpected', write ? 'unknown' : 'none', adv({ readBack: write }), base)
  }
}

// 任何抛出的东西 → AdminErrorInfo。写请求遇到网络失败／非信封体／取消，结果都是「未知」，只能同键重放或回读核对。
// 解冻不走幂等库、核对方式是回读（界面没有重放按钮）：结果未知时只建议回读身份状态，不建议同键重放。
function forRoute(i: AdminErrorInfo, ctx: ErrorContext): AdminErrorInfo {
  if (ctx.operationId === 'unfreezeUser' && i.effect === 'unknown') return { ...i, advice: adv({ readBack: true, retryable: i.advice.retryable }) }
  if (ctx.operationId === 'addMatcherInstrument' && i.advice.readBack) return { ...i, advice: { ...i.advice, readBack: false } }
  return i
}

export function mapError(e: unknown, ctx: ErrorContext = {}): AdminErrorInfo {
  return forRoute(mapErrorRaw(e, ctx), ctx)
}

function mapErrorRaw(e: unknown, ctx: ErrorContext): AdminErrorInfo {
  if (e instanceof ApiError) return mapApiError(e, ctx)
  const write = isWriteOp(ctx.operationId)
  const effect: Effect = write ? 'unknown' : 'none'
  const unknownWrite = adv({ replaySameKey: write, readBack: write })
  if (e instanceof UnreachableError) return info('unreachable', effect, { ...unknownWrite, retryable: true }, {})
  if (e instanceof BadResponseError) return info('bad_response', effect, unknownWrite, {})
  if (isObj(e) && e['name'] === 'AbortError') return info('aborted', effect, unknownWrite, {})
  return info('unexpected', effect, unknownWrite, {})
}

// ---- 写结果归类 ----

export type WriteOutcomeKind = 'all_applied' | 'all_pending' | 'partial_pending' | 'failed' | 'superseded' | 'cancelled' | 'mixed' | 'empty'

export interface WriteOutcome {
  kind: WriteOutcomeKind
  // 只有「全部 applied、且没有迟到结果、且至少一组」才为 true。
  allConfirmed: boolean
  // 任一组带 late（迟到结果）：红色告警，不算全部确认。
  hasLate: boolean
  counts: Record<GroupOutcome | 'unknown', number>
}

interface ResultLike {
  outcome: string
  late?: string
}

export function classifyWriteOutcome(response: { results: readonly ResultLike[] }): WriteOutcome {
  const counts: WriteOutcome['counts'] = { applied: 0, pending: 0, failed: 0, superseded: 0, cancelled: 0, unknown: 0 }
  let hasLate = false
  for (const r of response.results) {
    const known = (ENUM_VALUES['GroupResult.outcome'] as readonly string[]).includes(r.outcome)
    counts[known ? (r.outcome as GroupOutcome) : 'unknown'] += 1
    if (r.late !== undefined && r.late !== '') hasLate = true
  }
  const total = response.results.length
  const only = (o: GroupOutcome): boolean => counts[o] === total
  let kind: WriteOutcomeKind
  if (total === 0) kind = 'empty'
  else if (only('applied')) kind = 'all_applied'
  else if (only('pending')) kind = 'all_pending'
  else if (only('failed')) kind = 'failed'
  else if (only('superseded')) kind = 'superseded'
  else if (only('cancelled')) kind = 'cancelled'
  else if (counts.applied > 0 && counts.applied + counts.pending === total) kind = 'partial_pending'
  else kind = 'mixed'
  return { kind, allConfirmed: kind === 'all_applied' && !hasLate, hasLate, counts }
}
