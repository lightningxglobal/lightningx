import { describe, expect, it } from 'vitest'
import { ApiError, UnreachableError } from '../client.ts'
import { createPushMock } from './instrpush.ts'

const perms = (p: string[]) => ({ operator: 'ivy', permissions: new Set(p) })
const mk = (scenario = 'normal', p = ['state.read']) => createPushMock({ scenario, who: () => perms(p) })
const states = async (scenario?: string) => Object.fromEntries(((await mk(scenario).listInstrumentEndpoints()).items ?? []).map((e) => [e.name, e.state]))

describe('push mock', () => {
  it('默认场景：五种状态各有端点，必需采用方没有都采用，所以不是「在用」', async () => {
    const r = await mk().listInstrumentEndpoints()
    expect(r).toMatchObject({ status: 'ok', latest_release_id: '12', required_adopters_in_force: false })
    expect(new Set(r.items?.map((e) => e.state))).toEqual(new Set(['current', 'behind', 'staged', 'lost', 'unknown']))
    const skipped = r.items?.find((e) => e.last_result?.outcome === 'skipped')
    expect(skipped).toMatchObject({ name: 'pubgatewayd/pgw-1', state: 'behind' })
    expect(r.items?.find((e) => e.state === 'unknown')?.adopted_release_id).toBeUndefined()
    expect(r.items?.find((e) => e.state === 'unknown')?.last_known).toBeDefined()
  })
  it('场景：未配置、空集合、重启后全部 unknown、全部必需已采用、没有 release、不可达', async () => {
    expect(await mk('push-not-configured').listInstrumentEndpoints()).toEqual({ status: 'not_configured' })
    expect((await mk('push-empty').listInstrumentEndpoints()).items).toEqual([])
    expect(new Set(Object.values(await states('push-restart')))).toEqual(new Set(['unknown']))
    const inForce = await mk('push-in-force').listInstrumentEndpoints()
    expect(inForce.required_adopters_in_force).toBe(true)
    expect(inForce.items?.filter((e) => e.required).every((e) => e.state === 'current')).toBe(true)
    const noRel = await mk('push-no-release').listInstrumentEndpoints()
    expect(noRel.latest_release_id).toBeUndefined()
    expect(noRel.required_adopters_in_force).toBeUndefined()
    await expect(mk('push-down').listInstrumentEndpoints()).rejects.toBeInstanceOf(UnreachableError)
  })
  it('确认记录：新的在前；未知端点 404；存储读不到是 unknown；没有 state.read 是 403', async () => {
    const m = mk()
    const r = await m.listInstrumentEndpointAcks('gatewayd/gw-1')
    expect(r.status).toBe('ok')
    expect(r.items?.[0]?.release_id).toBe('11')
    expect((await m.listInstrumentEndpointAcks('gatewayd/gw-1', 1)).items).toHaveLength(1)
    expect(((await m.listInstrumentEndpointAcks('nope').catch((e: unknown) => e)) as ApiError).status).toBe(404)
    expect((await mk('push-acks-unknown').listInstrumentEndpointAcks('gatewayd/gw-1')).status).toBe('unknown')
    expect(((await mk('normal', []).listInstrumentEndpoints().catch((e: unknown) => e)) as ApiError).status).toBe(403)
  })
})

describe('push mock：人工动作（有状态）', () => {
  const base = { ref: 'INC-1', reason: 'stuck' }
  const admin = ['state.read', 'instrument.endpoints']
  const mkAdmin = (scenario = 'normal') => createPushMock({ scenario, who: () => perms(admin) })
  const rejected = async (p: Promise<unknown>): Promise<ApiError> => (await p.catch((e: unknown) => e)) as ApiError
  const reasonOf = (e: ApiError) => (e.data as { name: string; value: string }[] | undefined)?.find((x) => x.name === 'reason')?.value

  it('没有 instrument.endpoints 是 403；未知端点与未知集群组是 404（带原因词）', async () => {
    expect((await rejected(mk().resendInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'k' }))).status).toBe(403)
    const m = mkAdmin()
    const e = await rejected(m.resendInstrumentEndpoint('nobody/x', base, { idempotencyKey: 'k' }))
    expect([e.status, reasonOf(e)]).toEqual([404, 'unknown_endpoint'])
    const g = await rejected(m.resubmitInstrumentGroup('nope', base, { idempotencyKey: 'k' }))
    expect([g.status, reasonOf(g)]).toEqual([404, 'unknown_group'])
  })

  it('重发与重提：同键同体重放得原结果；同键异体 6002', async () => {
    const m = mkAdmin()
    const a = await m.resendInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'k1' })
    expect(a).toMatchObject({ replayed: false, action: 'resend', result: 'applied', endpoint: 'riskd/group-1', event_recorded: true })
    expect(await m.resendInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'k1' })).toMatchObject({ replayed: true, derived_request_id: a.derived_request_id })
    expect((await rejected(m.resendInstrumentEndpoint('riskd/group-1', { ...base, reason: 'other' }, { idempotencyKey: 'k1' }))).errCode).toBe(6002)
    expect(await m.resubmitInstrumentGroup('risk-1', base, { idempotencyKey: 'k2' })).toMatchObject({ action: 'resubmit', endpoints: ['riskd/group-1'] })
    // 组里唯一的成员已注销：整组拒绝 deregistered；倒退期间 regression_active，什么都不推
    await m.deregisterInstrumentEndpoint('riskd/group-1', { ...base, confirm: 'riskd/group-1' }, { idempotencyKey: 'k3' })
    expect(reasonOf(await rejected(m.resubmitInstrumentGroup('risk-1', base, { idempotencyKey: 'k4' })))).toBe('deregistered')
    expect(reasonOf(await rejected(mkAdmin('push-regression').resubmitInstrumentGroup('risk-1', base, { idempotencyKey: 'k5' })))).toBe('regression_active')
  })

  it('清除暂存：读口随之不再显示暂存；第二次 nothing_staged；resync 忘记暂存并说明', async () => {
    const m = mkAdmin()
    const staged = (await m.listInstrumentEndpoints()).items?.find((e) => e.name === 'mdsd/mds-1')
    expect(staged).toMatchObject({ state: 'staged', staged_release_id: '12' })
    expect(await m.clearInstrumentEndpointStaged('mdsd/mds-1', base, { idempotencyKey: 'c1' })).toMatchObject({ staged_cleared: true, staged_release_id: '12' })
    const after = (await m.listInstrumentEndpoints()).items?.find((e) => e.name === 'mdsd/mds-1')
    expect(after?.staged_release_id).toBeUndefined()
    expect(after?.state).toBe('behind')
    expect(reasonOf(await rejected(m.clearInstrumentEndpointStaged('mdsd/mds-1', base, { idempotencyKey: 'c2' })))).toBe('nothing_staged')
    expect(await m.resyncInstrumentEndpoint('mdsd/mds-1', base, { idempotencyKey: 'c3' })).toMatchObject({ staged_cleared: false })
    const fresh = mkAdmin()
    expect(await fresh.resyncInstrumentEndpoint('mdsd/mds-1', base, { idempotencyKey: 'r1' })).toMatchObject({ action: 'resync', staged_cleared: true, staged_release_id: '12' })
  })

  it('注销：键入的端点名不对是 422；必需采用方被注销后「是否都已采用」在没有它时重算；已注销的不能再推，状态里标出', async () => {
    const m = mkAdmin()
    expect((await rejected(m.deregisterInstrumentEndpoint('gatewayd/gw-1', { ...base, confirm: 'gw-1' }, { idempotencyKey: 'd0' }))).status).toBe(422)
    expect((await m.listInstrumentEndpoints()).required_adopters_in_force).toBe(false)
    const r = await m.deregisterInstrumentEndpoint('gatewayd/gw-1', { ...base, confirm: 'gatewayd/gw-1' }, { idempotencyKey: 'd1' })
    expect(r).toMatchObject({ action: 'deregister', was_required: true, already_deregistered: false, required_adopters_in_force: true })
    const list = await m.listInstrumentEndpoints()
    expect(list.required_adopters_in_force).toBe(true)
    expect(list.items?.filter((e) => e.deregistered).map((e) => e.name)).toEqual(['gatewayd/gw-1'])
    expect(reasonOf(await rejected(m.resendInstrumentEndpoint('gatewayd/gw-1', base, { idempotencyKey: 'd2' })))).toBe('deregistered')
  })

  it('权威倒退：红条事实；推送类动作 regression_active；没有倒退时裁决 not_in_regression', async () => {
    expect((await mkAdmin().listInstrumentEndpoints()).regression).toEqual({ active: false })
    expect(reasonOf(await rejected(mkAdmin().adjudicateAuthorityRegression({ ...base, action: 'false_alarm', confirm: 'ADJUDICATE-REGRESSION' }, { idempotencyKey: 'a0' })))).toBe('not_in_regression')
    const m = mkAdmin('push-regression')
    expect((await m.listInstrumentEndpoints()).regression).toMatchObject({ active: true, kind: 'higher_release', endpoint: 'riskd/group-1', reported_release_id: '14', catalog_head_release_id: '12' })
    expect(reasonOf(await rejected(m.resendInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'a1' })))).toBe('regression_active')
    expect(reasonOf(await rejected(m.resyncInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'a2' })))).toBe('regression_active')
  })

  it('裁决：「已处理」在目录还没补发时 still_behind（带仍超前的端点）；误报清除告警；补发后「已处理」被接受', async () => {
    const m = mkAdmin('push-regression')
    const behind = await rejected(m.adjudicateAuthorityRegression({ ...base, action: 'handled', confirm: 'ADJUDICATE-REGRESSION' }, { idempotencyKey: 'h1' }))
    expect([behind.status, behind.errCode, reasonOf(behind)]).toEqual([409, 6006, 'still_behind'])
    expect((await m.listInstrumentEndpoints()).regression?.active).toBe(true)
    expect((await rejected(m.adjudicateAuthorityRegression({ ...base, action: 'false_alarm', confirm: 'nope' as 'ADJUDICATE-REGRESSION' }, { idempotencyKey: 'h2' }))).status).toBe(422)
    expect(await m.adjudicateAuthorityRegression({ ...base, action: 'false_alarm', confirm: 'ADJUDICATE-REGRESSION' }, { idempotencyKey: 'h3' })).toMatchObject({ action: 'adjudicate', adjudication: 'false_alarm' })
    expect((await m.listInstrumentEndpoints()).regression).toEqual({ active: false })
    const fixed = mkAdmin('push-regression-fixed')
    expect(await fixed.adjudicateAuthorityRegression({ ...base, action: 'handled', confirm: 'ADJUDICATE-REGRESSION' }, { idempotencyKey: 'h4' })).toMatchObject({ adjudication: 'handled' })
    expect(await fixed.resendInstrumentEndpoint('riskd/group-1', base, { idempotencyKey: 'h5' })).toMatchObject({ action: 'resend' })
  })
})
