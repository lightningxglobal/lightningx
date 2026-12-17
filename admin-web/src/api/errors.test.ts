import { describe, expect, it } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from './client.ts'
import { ADMIN_ERROR_KINDS, classifyWriteOutcome, groupResultsOf, mapApiError, mapError, type ErrorContext } from './errors.ts'
import { ENUM_VALUES } from './generated/adminApi.ts'
import { IAM_RULE_REASONS } from './iam.ts'
import { en } from '../shared/i18n/locales/en.ts'
import { zhCN } from '../shared/i18n/locales/zh-CN.ts'

function api(status: number, code: number, extra: { msg?: string; reason?: string; data?: unknown[]; retryAfterMs?: string } = {}): ApiError {
  return new ApiError({
    status,
    errCode: code,
    errMsg: extra.msg ?? 'm',
    retry: '',
    retryAfterMs: extra.retryAfterMs ?? '0',
    requestId: 'rq',
    ...(extra.reason !== undefined ? { reason: extra.reason } : {}),
    ...(extra.data !== undefined ? { data: extra.data } : {}),
  })
}
const groups = [
  { group: '1', intent_id: 'adm-a-g1', outcome: 'pending', reason: 'not_sent', attempts: '1', elapsed_ms: '5' },
  { group: '2', intent_id: 'adm-a-g2', outcome: 'pending', reason: 'not_connected', attempts: '1', elapsed_ms: '5' },
]
const zh = (k: string) => k.split('.').reduce<unknown>((x, p) => (x as Record<string, unknown>)[p], zhCN) as string
const M = (e: ApiError, ctx: ErrorContext = {}) => mapApiError(e, ctx)

describe('错误码分支', () => {
  it('2013：认证失败，没有任何副作用', () => {
    const i = M(api(401, 2013))
    expect(i).toMatchObject({ kind: 'auth_failed', effect: 'not_sent', code: 2013 })
  })
  it('2014、1001、422、1017', () => {
    expect(M(api(403, 2014)).kind).toBe('forbidden')
    expect(M(api(422, 1001)).kind).toBe('invalid_params')
    expect(M(api(422, 7777)).kind).toBe('invalid_params')
    expect(M(api(404, 1017)).kind).toBe('not_found')
  })
  it('3014：可重试、同键可用，retry_after_ms 保持字符串', () => {
    const i = M(api(429, 3014, { retryAfterMs: '2000' }))
    expect(i).toMatchObject({ kind: 'rate_limited', retryAfterMs: '2000', effect: 'not_sent' })
    expect(i.advice).toMatchObject({ retryable: true, replaySameKey: true, newKey: false })
  })
  it('6002：换新键并重走确认', () => {
    const i = M(api(409, 6002))
    expect(i.kind).toBe('key_conflict')
    expect(i.advice).toMatchObject({ newKey: true, replaySameKey: false })
  })
  it('6003：data 是 {name,value} 数组，不是逐组结果', () => {
    const e = api(409, 6003, { data: [{ name: 'request_id', value: 'adm-x' }] })
    const i = M(e)
    expect(i.kind).toBe('key_busy')
    expect(i.groupResults).toBeUndefined()
    expect(i.busyRequestId).toBe('adm-x')
    expect(groupResultsOf(e.data)).toBeNull()
    // 即使同一个数组碰巧出现在 9001 上也不是逐组结果
    expect(M(api(503, 9001, { reason: 'internal', data: e.data })).kind).toBe('internal')
  })
  it('6003 没有 request_id 项时也不崩', () => {
    expect(M(api(409, 6003)).busyRequestId).toBeUndefined()
    expect(M(api(409, 6003, { data: [{ name: 'x', value: 1 }] })).busyRequestId).toBeUndefined()
  })
  it('6006 按路由细分', () => {
    expect(M(api(409, 6006), { operationId: 'setMark' }).kind).toBe('stale_version')
    expect(M(api(409, 6006), { operationId: 'setAccountStatus' }).kind).toBe('stale_version')
    expect(M(api(409, 6006), { operationId: 'setAccountDisposition' }).kind).toBe('stale_version')
    expect(M(api(409, 6006), { operationId: 'cancelPending' }).kind).toBe('cancel_terminal')
    expect(M(api(409, 6006), { operationId: 'closeFundsRequest' }).kind).toBe('close_refused')
    expect(M(api(409, 6006, { msg: '???' }), { operationId: 'openSystemAccount' }).kind).toBe('conflict')
    expect(M(api(409, 6006)).kind).toBe('conflict')
    // 过期版本：重新读取后走新表单重提；不引导换新键
    expect(M(api(409, 6006), { operationId: 'setMark' }).advice).toMatchObject({ readBack: true, newKey: false, replaySameKey: false })
  })
  it('9006：部分组未确认，逐组结果取自 data，同键重放、不换键', () => {
    const i = M(api(502, 9006, { data: groups }))
    expect(i).toMatchObject({ kind: 'partial_pending', effect: 'partial' })
    expect(i.groupResults).toHaveLength(2)
    expect(i.advice).toMatchObject({ replaySameKey: true, newKey: false })
    expect(M(api(502, 9006)).groupResults).toBeUndefined()
  })
  it('其余码：未预期；写请求结果未知，读请求无副作用', () => {
    expect(M(api(500, 1234), { operationId: 'tradingHalt' })).toMatchObject({ kind: 'unexpected', effect: 'unknown' })
    expect(M(api(500, 1234), { operationId: 'getState' })).toMatchObject({ kind: 'unexpected', effect: 'none' })
    expect(M(api(500, 1234))).toMatchObject({ kind: 'unexpected', effect: 'none' })
  })
})

describe('9001 分流', () => {
  it('带逐组数组（元素带 outcome／intent_id）＝全组不可达：待生效，绝不是未发出，绝不换键', () => {
    const i = M(api(503, 9001, { reason: 'all_unreachable', data: groups }), { operationId: 'tradingHalt' })
    expect(i).toMatchObject({ kind: 'all_unreachable', effect: 'pending' })
    expect(i.advice.newKey).toBe(false)
    expect(i.groupResults).toHaveLength(2)
    expect(zh(i.i18nKey)).not.toMatch(/未发出|没有发出/)
    // 即使没有 reason，只要数组带逐组结果就是全不可达
    expect(M(api(503, 9001, { data: groups })).kind).toBe('all_unreachable')
    // 只带 intent_id 或只带 outcome 的元素也算
    expect(groupResultsOf([{ intent_id: 'x' }])).not.toBeNull()
    expect(groupResultsOf([{ outcome: 'pending' }])).not.toBeNull()
    // 数组里混进一个不是逐组结果的元素，整体不算
    expect(groupResultsOf([{ outcome: 'pending' }, { name: 'a', value: 'b' }])).toBeNull()
    expect(groupResultsOf([])).toBeNull()
    expect(groupResultsOf('x')).toBeNull()
    expect(groupResultsOf([1])).toBeNull()
  })
  it('推送的人工动作：6006 与 404（unknown_endpoint）都是「被拒、什么都没改」，原因词在 closeData.reason；其余照常', () => {
    for (const operationId of ['resendInstrumentEndpoint', 'resyncInstrumentEndpoint', 'clearInstrumentEndpointStaged', 'resubmitInstrumentGroup', 'deregisterInstrumentEndpoint', 'adjudicateAuthorityRegression'] as const) {
      const refused = M(api(409, 6006, { data: [{ name: 'reason', value: 'regression_active' }] }), { operationId })
      expect(refused, operationId).toMatchObject({ kind: 'push_action_refused', effect: 'not_sent', closeData: { reason: 'regression_active' } })
      expect(M(api(404, 1017, { data: [{ name: 'reason', value: 'unknown_endpoint' }] }), { operationId })).toMatchObject({ kind: 'push_action_refused', closeData: { reason: 'unknown_endpoint' } })
    }
    // 别的路由的 1017 不受影响；推送动作的 9001 audit_degraded 仍是「未发出」
    expect(M(api(404, 1017, {}), { operationId: 'tradingHalt' }).kind).toBe('not_found')
    expect(M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'deregisterInstrumentEndpoint' })).toMatchObject({ kind: 'audit_degraded', effect: 'not_sent' })
  })
  it('冻结路由上的全组不可达仍按逐组结果处理', () => {
    expect(M(api(503, 9001, { reason: 'all_unreachable', data: groups }), { operationId: 'freezeUser' }).kind).toBe('all_unreachable')
  })
  it('reason=all_unreachable 但没带数组：仍是待生效', () => {
    expect(M(api(503, 9001, { reason: 'all_unreachable' })).kind).toBe('all_unreachable')
  })
  it('冻结路由：凡不带逐组结果的 9001 一律「状态未知」，用同键、不换键，绝不写未发出', () => {
    for (const reason of [...ENUM_VALUES['Error.reason'], 'brand_new', undefined].filter((r) => r !== 'all_unreachable')) {
      const i = M(api(503, 9001, reason === undefined ? {} : { reason }), { operationId: 'freezeUser' })
      expect(i.kind, String(reason)).toBe('freeze_state_unknown')
      expect(i.effect).toBe('unknown')
      expect(i.advice).toMatchObject({ replaySameKey: reason !== 'unknown_group', newKey: false, readBack: true })
      expect(zh(i.i18nKey)).toContain('状态未知')
      expect(zh(i.i18nKey)).toContain('同一个 Idempotency-Key')
      expect(zh(i.i18nKey)).not.toMatch(/未发出|没有发出/)
    }
    // 重放也一样
    expect(M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'freezeUser', isReplay: true }).kind).toBe('freeze_state_unknown')
    // 其他路由的 audit_degraded 不受影响
    expect(M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'unfreezeUser' }).kind).toBe('audit_degraded')
  })
  it('audit_degraded：首次＝未发出；重放＝后端拒绝，原命令状态未知', () => {
    const first = M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'tradingResume' })
    expect(first).toMatchObject({ kind: 'audit_degraded', effect: 'not_sent' })
    expect(zh(first.i18nKey)).toMatch(/没有发出/)
    const replay = M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'tradingResume', isReplay: true })
    expect(replay).toMatchObject({ kind: 'audit_degraded_replay', effect: 'unknown' })
    expect(zh(replay.i18nKey)).toContain('后端拒绝了本次请求，原命令状态未知')
    expect(zh(replay.i18nKey)).not.toMatch(/没有发出|未发出/)
  })
  it('批准路由的 audit_degraded（首次与重放）：状态未知，账户可能已开通，回读核对、不换键，绝不写未发出', () => {
    for (const isReplay of [false, true]) {
      const i = M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'openSystemAccount', isReplay })
      expect(i).toMatchObject({ kind: 'approve_audit_unknown', effect: 'unknown' })
      expect(i.advice).toMatchObject({ readBack: true, newKey: false })
      expect(zh(i.i18nKey)).toContain('状态未知')
      expect(zh(i.i18nKey)).not.toMatch(/没有发出|未发出/)
    }
    // 开通路由的其它 9001 不受影响
    expect(M(api(503, 9001, { reason: 'unavailable' }), { operationId: 'openSystemAccount' }).kind).toBe('unavailable')
  })
  it('冻结路由的 6006：身份可能已冻结，状态未知，同键重试，不是 conflict／未发出', () => {
    const i = M(api(409, 6006, { msg: 'a newer change for this resource is still pending: send a newer version' }), { operationId: 'freezeUser' })
    expect(i).toMatchObject({ kind: 'freeze_stale_unknown', effect: 'unknown' })
    expect(i.advice).toMatchObject({ replaySameKey: true, newKey: false, readBack: true })
    expect(zh(i.i18nKey)).toContain('身份可能已冻结')
    expect(zh(i.i18nKey)).toContain('同一个 Idempotency-Key')
    expect(zh(i.i18nKey)).not.toMatch(/没有发出|未发出/)
    expect(M(api(409, 6006), { operationId: 'unfreezeUser' }).kind).toBe('conflict')
  })
  it.each([
    ['idempotency_full', 'idempotency_full', 'not_sent'],
    ['unavailable', 'unavailable', 'not_sent'],
    ['internal', 'internal', 'not_sent'],
    ['unknown_group', 'unknown_group', 'unknown'],
    ['freeze_failed', 'freeze_failed', 'unknown'],
    ['unfreeze_failed', 'unfreeze_failed', 'unknown'],
    ['provision_failed', 'provision_failed', 'unknown'],
    ['subsystem_unknown', 'subsystem_unknown', 'unknown'],
    ['force_close_unknown', 'position_unknown', 'unknown'],
  ])('reason %s → %s（%s）', (reason, kind, effect) => {
    const i = M(api(503, 9001, { reason }), { operationId: reason === 'force_close_unknown' ? 'closePosition' : 'adjustAccount' })
    expect(i).toMatchObject({ kind, effect, reason, reasonKnown: true })
  })
  it('冻结 unknown_group：不建议重放（必然再得 unknown_group），只回读与人工；freeze_failed 仍同键重放', () => {
    const u = M(api(503, 9001, { reason: 'unknown_group' }), { operationId: 'freezeUser' })
    expect(u.advice).toMatchObject({ replaySameKey: false, readBack: true, manual: true, newKey: false })
    expect(M(api(503, 9001, { reason: 'freeze_failed' }), { operationId: 'freezeUser' }).advice).toMatchObject({ replaySameKey: true, manual: false })
  })
  it('解冻结果未知（unfreeze_failed、网络失败）：只建议回读，不建议同键重放；未发出的不受影响', () => {
    const a = M(api(503, 9001, { reason: 'unfreeze_failed' }), { operationId: 'unfreezeUser' })
    expect(a).toMatchObject({ kind: 'unfreeze_failed', effect: 'unknown' })
    expect(a.advice).toMatchObject({ replaySameKey: false, readBack: true, newKey: false })
    expect(mapError(new UnreachableError(), { operationId: 'unfreezeUser' }).advice).toMatchObject({ replaySameKey: false, readBack: true })
    expect(M(api(503, 9001, { reason: 'audit_degraded' }), { operationId: 'unfreezeUser' }).advice.replaySameKey).toBe(true)
  })
  it('未知 reason、缺 reason：回退通用「状态未知」，不崩溃', () => {
    const a = M(api(503, 9001, { reason: 'from_the_future' }))
    expect(a).toMatchObject({ kind: 'state_unknown', effect: 'unknown', reason: 'from_the_future', reasonKnown: false })
    expect(a.advice.newKey).toBe(false)
    expect(M(api(503, 9001)).kind).toBe('state_unknown')
    expect(M(api(503, 9001)).reasonKnown).toBeUndefined()
  })
  it('不解析 err_msg 做判别：err_msg 写什么都不改变 9001 的分类', () => {
    expect(M(api(503, 9001, { reason: 'internal', msg: 'audit is degraded' })).kind).toBe('internal')
    expect(M(api(503, 9001, { reason: 'audit_degraded', msg: 'request could not be planned' })).kind).toBe('audit_degraded')
  })
  it('pending 的逐组 reason 可以字面等于 not_sent，原样保留，不被翻成「未发出」', () => {
    const i = M(api(503, 9001, { reason: 'all_unreachable', data: groups }))
    expect(i.groupResults?.[0]?.reason).toBe('not_sent')
    expect(JSON.stringify(zhCN.adminErrors)).not.toContain('not_sent')
  })
})

describe('非信封错误', () => {
  it('网络失败、非信封体、取消：写请求结果未知，同键重放；读请求无副作用', () => {
    expect(mapError(new UnreachableError(), { operationId: 'tradingHalt' })).toMatchObject({ kind: 'unreachable', effect: 'unknown', advice: { replaySameKey: true, newKey: false } })
    expect(mapError(new UnreachableError(), { operationId: 'getState' })).toMatchObject({ kind: 'unreachable', effect: 'none' })
    expect(mapError(new BadResponseError(502, 'x'), { operationId: 'freezeUser' })).toMatchObject({ kind: 'bad_response', effect: 'unknown' })
    expect(mapError(new DOMException('x', 'AbortError'))).toMatchObject({ kind: 'aborted', effect: 'none' })
    expect(mapError(new DOMException('x', 'AbortError'), { operationId: 'setMark' })).toMatchObject({ kind: 'aborted', effect: 'unknown' })
    expect(mapError(new TypeError('x'))).toMatchObject({ kind: 'unexpected', effect: 'none' })
    expect(mapError('oops', { operationId: 'setMark' })).toMatchObject({ kind: 'unexpected', effect: 'unknown' })
  })
  it('mapError 对 ApiError 走 mapApiError', () => {
    expect(mapError(api(403, 2014)).kind).toBe('forbidden')
  })
})

describe('文案', () => {
  it('每个 kind 的 i18n 键在 zh-CN 与 en 都有', () => {
    for (const k of ADMIN_ERROR_KINDS) {
      expect((zhCN.adminErrors as Record<string, string>)[k], k).toBeTruthy()
      expect((en.adminErrors as Record<string, string>)[k], k).toBeTruthy()
    }
    expect(Object.keys(zhCN.adminErrors).sort()).toEqual([...ADMIN_ERROR_KINDS].sort())
  })
  it('生成枚举里的每个 reason 都被处理成具名分类（不是回退）', () => {
    for (const reason of ENUM_VALUES['Error.reason']) {
      if (reason === 'all_unreachable') continue
      // 6014 的 reason 不在 9001 上出现（见下一条）
      if ((IAM_RULE_REASONS as readonly string[]).includes(reason)) continue
      expect(M(api(503, 9001, { reason }), { operationId: reason === 'force_close_unknown' ? 'closePosition' : reason === 'tier_unknown' ? 'pinAccountTier' : reason === 'catalog_unknown' ? 'listInstrument' : reason === 'catalog_retirement_pending' ? 'delistInstrument' : undefined }).kind, reason).not.toBe('state_unknown')
    }
  })
})

describe('手工平仓的错误（契约 7a）', () => {
  const d = (...kv: [string, string][]) => kv.map(([name, value]) => ({ name, value }))
  const C = { operationId: 'closePosition' as const }
  it('拒绝原因：409/6006 与 422/1001 account_not_found 都是 position_refused，确定未发出，原因进 closeData', () => {
    for (const reason of ['no_position', 'qty_exceeds', 'no_band_reference', 'account_insolvent', 'instrument_delisted']) {
      const i = M(api(409, 6006, { data: d(['reason', reason]) }), C)
      expect(i, reason).toMatchObject({ kind: 'position_refused', effect: 'not_sent', closeData: { reason } })
    }
    expect(M(api(422, 1001, { data: d(['reason', 'account_not_found']) }), C)).toMatchObject({ kind: 'position_refused', closeData: { reason: 'account_not_found' } })
    expect(M(api(422, 1001), C).kind).toBe('invalid_params')
  })
  it('6006 reason=partial 不再是特殊类：旧的部分结算分支已删除，按普通拒绝处理', () => {
    const i = M(api(409, 6006, { data: d(['reason', 'partial']) }), C)
    expect(i).toMatchObject({ kind: 'position_refused', effect: 'not_sent' })
  })
  it('9001 force_close_unknown：结果未知，同键重试；不说未发出', () => {
    const i = M(api(503, 9001, { reason: 'force_close_unknown' }), C)
    expect(i).toMatchObject({ kind: 'position_unknown', effect: 'unknown' })
    expect(i.advice).toMatchObject({ replaySameKey: true, newKey: false })
    expect(zh(i.i18nKey)).not.toMatch(/没有发出|未发出/)
    // 网络失败同样是结果未知
    expect(mapError(new UnreachableError(), C).effect).toBe('unknown')
  })
})

describe('IAM 写的错误', () => {
  it('6014 的 reason 全部在生成枚举里、都有中英文案；没有 role_in_use', () => {
    for (const r of IAM_RULE_REASONS) {
      expect(ENUM_VALUES['Error.reason'] as readonly string[], r).toContain(r)
      expect(((zhCN.iam.reasons as Record<string, string>)[r]), r).toBeTruthy()
      expect(((en.iam.reasons as Record<string, string>)[r]), r).toBeTruthy()
    }
    expect(IAM_RULE_REASONS).not.toContain('role_in_use')
    const i = M(api(409, 6014, { reason: 'last_super_admin' }), { operationId: 'disableAdmin' })
    expect(i).toMatchObject({ kind: 'iam_rule', effect: 'not_sent', reason: 'last_super_admin', reasonKnown: true })
  })
  it('IAM 写的 9001（含 audit_degraded）一律状态未知，同键重试收口', () => {
    for (const reason of ['audit_degraded', 'unavailable', undefined]) {
      const i = M(api(503, 9001, reason ? { reason } : {}), { operationId: 'createAdmin' })
      expect(i, String(reason)).toMatchObject({ kind: 'iam_state_unknown', effect: 'unknown' })
      expect(i.advice).toMatchObject({ replaySameKey: true, newKey: false })
    }
  })
})

describe('classifyWriteOutcome', () => {
  const r = (outcome: string, late?: string) => ({ outcome, ...(late ? { late } : {}) })
  it('只有全部 applied 才是全部确认', () => {
    expect(classifyWriteOutcome({ results: [r('applied'), r('applied')] })).toMatchObject({ kind: 'all_applied', allConfirmed: true })
  })
  it('部分 pending 不是全部确认', () => {
    const o = classifyWriteOutcome({ results: [r('applied'), r('pending')] })
    expect(o).toMatchObject({ kind: 'partial_pending', allConfirmed: false })
    expect(o.counts).toMatchObject({ applied: 1, pending: 1 })
  })
  it('其余类别', () => {
    expect(classifyWriteOutcome({ results: [r('pending'), r('pending')] }).kind).toBe('all_pending')
    expect(classifyWriteOutcome({ results: [r('failed')] })).toMatchObject({ kind: 'failed', allConfirmed: false })
    expect(classifyWriteOutcome({ results: [r('superseded')] }).kind).toBe('superseded')
    expect(classifyWriteOutcome({ results: [r('cancelled')] }).kind).toBe('cancelled')
    expect(classifyWriteOutcome({ results: [r('applied'), r('failed')] }).kind).toBe('mixed')
    expect(classifyWriteOutcome({ results: [r('pending'), r('failed')] }).kind).toBe('mixed')
    expect(classifyWriteOutcome({ results: [] })).toMatchObject({ kind: 'empty', allConfirmed: false })
  })
  it('带 late：告警，且不算全部确认', () => {
    const o = classifyWriteOutcome({ results: [r('applied', 'late_applied'), r('applied')] })
    expect(o).toMatchObject({ kind: 'all_applied', hasLate: true, allConfirmed: false })
    expect(classifyWriteOutcome({ results: [r('applied', '')] }).allConfirmed).toBe(true)
  })
  it('不认识的 outcome 值按未确认处理', () => {
    const o = classifyWriteOutcome({ results: [r('applied'), r('weird')] })
    expect(o).toMatchObject({ kind: 'mixed', allConfirmed: false })
    expect(o.counts.unknown).toBe(1)
  })
})

describe('用户等级写的错误（契约 4）', () => {
  const d = (...kv: [string, string][]) => kv.map(([name, value]) => ({ name, value }))
  for (const op of ['pinAccountTier', 'unpinAccountTier'] as const) {
    it(`${op}：409/6006 与 422/1001 account_not_found 是 tier_refused，确定未发出，reason 原样进 closeData`, () => {
      expect(M(api(409, 6006, { data: d(['reason', 'rejected']) }), { operationId: op })).toMatchObject({ kind: 'tier_refused', effect: 'not_sent', closeData: { reason: 'rejected' } })
      expect(M(api(409, 6006, { data: d(['reason', 'tier_out_of_range']) }), { operationId: op }).closeData).toEqual({ reason: 'tier_out_of_range' })
      expect(M(api(422, 1001, { data: d(['reason', 'account_not_found']) }), { operationId: op })).toMatchObject({ kind: 'tier_refused', closeData: { reason: 'account_not_found' } })
      expect(M(api(422, 1001), { operationId: op }).kind).toBe('invalid_params')
    })
    it(`${op}：9001 tier_unknown 结果未知，保守，同键重试，不是「未发出」`, () => {
      const i = M(api(503, 9001, { reason: 'tier_unknown' }), { operationId: op })
      expect(i).toMatchObject({ kind: 'tier_unknown', effect: 'unknown' })
      expect(i.advice).toMatchObject({ replaySameKey: true, retryable: true, newKey: false })
    })
  }
})
