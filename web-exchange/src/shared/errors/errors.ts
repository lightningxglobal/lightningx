// 错误信封到本站文案与处置（规划 6.8、7.3）。
//  - 文案：按错误码取本站两种语言的说法（errors 命名空间的 code.cNNNN）；没有对应文案的码用通用提示。
//    服务端的 err_msg 是简体中文，不直接显示，只进「详情」（连同错误码与请求号，方便测试用户报问题）。
//  - 处置：一律看信封里的 retry，不按 HTTP 状态猜。
import { ApiError } from '../../api/client'
import type { ErrorEnvelope } from '../../api/types'
import { i18n } from '../i18n'

export interface ErrorView {
  /** 给用户看的话（本站文案，当前界面语言）。 */
  message: string
  /** 以下三项进「详情」；没有信封时为 null。 */
  code: number | null
  requestId: string | null
  /** 服务端原文（简体中文）或传输层的错误描述。 */
  serverMessage: string | null
}

export const CODE = {
  notEnabled: 1017,
  authLost: 2009,
  badLogin: 2010,
  scopeDenied: 2015,
  mfaRequired: 2016,
  rateLimited: 3014,
  conflict: 6002,
  outcomePending: 6012,
  outcomeUnconfirmed: 6013,
  degraded: 9001,
  unavailable: 9003,
} as const

export function envelopeOf(e: unknown): ErrorEnvelope | null {
  return e instanceof ApiError ? e.envelope : null
}

export function codeOf(e: unknown): number | null {
  return envelopeOf(e)?.errCode ?? null
}

/** 本站对某个错误码的文案；没有就返回 null（调用方用通用提示）。 */
export function copyForCode(code: number): string | null {
  const key = `errors:code.c${code}`
  // 键是运行时拼的，类型系统查不了：exists 查过再取
  return i18n.exists(key) ? i18n.t(key as never) : null
}

/** 把任何抛出来的东西变成给用户看的话与详情。scenario：功能包对特定场景更具体的说法（已经是文案），优先于按码的通用文案。 */
export function describeError(e: unknown, scenario?: string): ErrorView {
  const env = envelopeOf(e)
  if (env !== null) {
    return { message: scenario ?? copyForCode(env.errCode) ?? i18n.t('errors:generic'), code: env.errCode, requestId: env.requestId === '' ? null : env.requestId, serverMessage: env.errMsg }
  }
  const serverMessage = e instanceof Error ? e.message : String(e)
  if (e instanceof ApiError) {
    const message = e.kind === 'network' ? i18n.t('errors:network') : e.kind === 'bad-response' ? i18n.t('errors:badResponse') : e.kind === 'session-renewed' ? i18n.t('errors:sessionRenewed') : i18n.t('errors:generic')
    return { message: scenario ?? message, code: null, requestId: null, serverMessage }
  }
  return { message: scenario ?? i18n.t('errors:generic'), code: null, requestId: null, serverMessage }
}

/**
 * 处置（7.3）：
 *  never        改请求才可能成功，原样重发无用——让用户改输入；
 *  own-action   用户先做件事（入金、撤单、验证邮箱）再试——不给重试按钮；
 *  wait         等一下会自己好——给重试按钮，按 retryAfterMs 等，不自动重试写操作；
 *  backoff      服务端瞬态故障——给重试按钮；
 *  unknown      没拿到信封（网络不通、代理 502）——可以重试，结果未知的写操作要用同一个幂等键。
 */
export type Disposition = 'never' | 'own-action' | 'wait' | 'backoff' | 'unknown'

export function dispositionOf(e: unknown): Disposition {
  switch (envelopeOf(e)?.retry) {
    case 'RETRY_NEVER':
      return 'never'
    case 'RETRY_AFTER_OWN_ACTION':
      return 'own-action'
    case 'RETRY_AFTER_WAIT':
      return 'wait'
    case 'RETRY_BACKOFF':
      return 'backoff'
    case undefined:
      return 'unknown'
  }
}

/** An interrupted request may have reached the server. Session renewal proves this write was not replayed. */
export function hasUnknownWriteOutcome(e: unknown): boolean {
  return envelopeOf(e) === null && !(e instanceof ApiError && e.kind === 'session-renewed')
}

/** 要不要给「重试」按钮。写操作永不自动重试；读操作可以自己退避重拉。 */
export function canRetry(e: unknown): boolean {
  const d = dispositionOf(e)
  return d === 'wait' || d === 'backoff' || d === 'unknown'
}

/** 服务端要求至少等多久再试（毫秒）；没说就是 0。 */
export function retryAfterMs(e: unknown): bigint {
  return envelopeOf(e)?.retryAfterMs ?? 0n
}

const is = (code: number) => (e: unknown): boolean => codeOf(e) === code

/** 2009：刷新也不认，真的丢了登录（请求层已经刷新并重放过一次）。回登录页。 */
export const isAuthLost = is(CODE.authLost)
/** 2015：权限范围不足；邮箱未验证共用此码。不刷新、不重登；提示「可能是邮箱尚未验证」并给出去验证的入口（5.2）。 */
export const isScopeDenied = is(CODE.scopeDenied)
/** 2016：密码正确但要第二步。用应答 data 里的 ticket 进登录第二步。 */
export const isMfaRequired = is(CODE.mfaRequired)
/** 3014：太频繁，稍后再试。 */
export const isRateLimited = is(CODE.rateLimited)
/** 9001／9003：暂时不可用，可重试。9001 与 6012 不代表「委托不存在」或「没执行」。 */
export const isTemporarilyUnavailable = (e: unknown): boolean => codeOf(e) === CODE.degraded || codeOf(e) === CODE.unavailable

/**
 * 写操作的幂等键：一次提交一个键，这次提交的重试（用户点重试、令牌续期后的自动重放）都用同一个；
 * 用户改了内容再提交就换新的（同一个键配不同请求体会被拒，6002）。
 */
export function newIdempotencyKey(): string {
  return globalThis.crypto.randomUUID()
}
