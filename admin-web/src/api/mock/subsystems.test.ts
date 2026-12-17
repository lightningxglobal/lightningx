import { describe, expect, it } from 'vitest'
import { ApiError } from '../client.ts'
import { createMockApi } from './index.ts'

const o = (k: string) => ({ idempotencyKey: k })
const body = { ref: 'OPS-1', reason: '维护' }
const api = (role = 'super-admin') => createMockApi(() => `mock:${role}`)

describe('mock：子系统暂停／继续（有状态）', () => {
  it('六个假子系统（含两个只读项）；暂停→paused、继续→running，最近一次指令带上', async () => {
    const a = api()
    const list = (await a.listSubsystems()).subsystems
    expect(list.map((x) => x.id)).toEqual(['accountd', 'gatewayd', 'matcherd', 'mdsd', 'pubgatewayd', 'riskd'])
    expect(list.find((x) => x.id === 'gatewayd')?.state).toBe('running')
    const r = await a.pauseSubsystem('gatewayd', body, o('k1'))
    expect(r).toMatchObject({ result: 'ok', state: 'paused', replayed: false })
    const g = (await a.listSubsystems()).subsystems.find((x) => x.id === 'gatewayd')
    expect(g).toMatchObject({ state: 'paused', last: { action: 'pause', result: 'ok' } })
    expect(await a.resumeSubsystem('gatewayd', body, o('k2'))).toMatchObject({ state: 'running' })
  })

  it('同键同体＝replayed；同键异体＝6002', async () => {
    const a = api()
    await a.pauseSubsystem('gatewayd', body, o('k1'))
    expect(await a.pauseSubsystem('gatewayd', body, o('k1'))).toMatchObject({ replayed: true })
    await expect(a.pauseSubsystem('gatewayd', { ...body, ref: 'X' }, o('k1'))).rejects.toMatchObject({ errCode: 6002 })
  })

  it('行情服务 not_supported；账户服务 9001 subsystem_unknown，同键重试收口；未知编号 1017；无权限 2014', async () => {
    const a = api()
    expect(await a.pauseSubsystem('mdsd', body, o('k1'))).toMatchObject({ result: 'not_supported', state: 'not_supported' })
    await expect(a.pauseSubsystem('accountd', body, o('k2'))).rejects.toMatchObject({ errCode: 9001, reason: 'subsystem_unknown' })
    expect(await a.pauseSubsystem('accountd', body, o('k2'))).toMatchObject({ result: 'ok', state: 'paused' })
    await expect(a.pauseSubsystem('nope', body, o('k3'))).rejects.toMatchObject({ errCode: 1017 })
    const e = await api('resumer').pauseSubsystem('gatewayd', body, o('k4')).catch((x: unknown) => x)
    expect(e).toBeInstanceOf(ApiError)
    expect((e as ApiError).errCode).toBe(2014)
  })

  it('健康：各状态、not_supported、timeout、成员列表；只读项带 readonly 且不能暂停（422）', async () => {
    const a = api()
    const by = Object.fromEntries((await a.listSubsystems()).subsystems.map((x) => [x.id, x]))
    expect(by['gatewayd']?.health?.status).toBe('ok')
    expect(by['pubgatewayd']?.health).toMatchObject({ status: 'degraded', details_truncated: true })
    expect(by['mdsd']?.health).toMatchObject({ status: 'unknown', probe_error: 'not_supported' })
    expect(by['accountd']?.health).toMatchObject({ status: 'unknown', probe_error: 'timeout' })
    expect(by['matcherd']).toMatchObject({ readonly: true, state: 'readonly' })
    expect(by['matcherd']?.health?.members).toHaveLength(2)
    expect(by['riskd']?.health?.members).toBeUndefined()
    await expect(a.pauseSubsystem('matcherd', body, o('k9'))).rejects.toMatchObject({ errCode: 1001 })
  })
})
