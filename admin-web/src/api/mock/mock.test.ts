import { describe, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from '../client.ts'
import { PERMISSIONS, ROLES, ROLE_NAMES } from '../generated/perms.ts'
import { SLOW_MS, createMockApi } from './index.ts'

const api = (t: string | null) => createMockApi(() => t)

describe('mock api', () => {
  it('perms.go 的权限与角色（脚本生成，不写死个数），每个角色权限都在表内', () => {
    expect(PERMISSIONS).toContain('audit.read')
    expect(ROLE_NAMES).toContain('auditor')
    for (const r of ROLE_NAMES) for (const p of ROLES[r]) expect(PERMISSIONS).toContain(p)
  })

  it.each(ROLE_NAMES.map((r) => [r]))('whoami 对角色 %s 可选，权限正是该角色的', async (r) => {
    const w = await api(`mock:${r}`).whoami()
    expect(w.roles).toEqual([r])
    expect([...w.permissions].sort()).toEqual([...ROLES[r]].sort())
  })

  it('多角色取并集', async () => {
    const w = await api('mock:adjuster,risk-reader').whoami()
    expect(w.permissions).toContain('risk.read')
    expect(w.permissions).toContain('ledger.adjust')
  })

  it('特殊令牌：认证失败、不可达、非信封体', async () => {
    await expect(api('mock:2013').whoami()).rejects.toMatchObject({ errCode: 2013 })
    await expect(api('mock:2013').whoami()).rejects.toBeInstanceOf(ApiError)
    await expect(api(null).whoami()).rejects.toBeInstanceOf(ApiError)
    await expect(api('mock:nonrole').whoami()).rejects.toBeInstanceOf(ApiError)
    await expect(api('mock:down').whoami()).rejects.toBeInstanceOf(UnreachableError)
    await expect(api('mock:bad').whoami()).rejects.toBeInstanceOf(BadResponseError)
  })

  it('state fixture：两个风控组就绪、无待办；每次返回独立副本', async () => {
    const a = await api('mock:resumer').state()
    expect(a.groups).toHaveLength(2)
    expect(a.groups.every((g) => g.status === 'ok' && g.ready)).toBe(true)
    expect(a.pending).toEqual([])
    a.groups.pop()
    expect((await api('mock:resumer').state()).groups).toHaveLength(2)
    await expect(api('x').state()).rejects.toBeInstanceOf(ApiError)
  })
})

describe('state 场景（?scenario=）', () => {
  const withScenario = (name: string) => {
    window.history.replaceState(null, '', `/?scenario=${name}`)
    const a = createMockApi(() => 'mock:resumer')
    window.history.replaceState(null, '', '/')
    return a
  }
  it('固定数据场景', async () => {
    expect((await withScenario('late').state()).pending.some((p) => p.late)).toBe(true)
    expect((await withScenario('audit_degraded').state()).audit_degraded).toBe(true)
    expect((await withScenario('unreachable').state()).groups[1]).toEqual({ group: '2', status: 'unreachable' })
    expect((await withScenario('halt').state()).groups[0]?.trading_halt?.platform).toBe(true)
    expect((await withScenario('pending').state()).pending[0]?.state).toBe('pending')
    expect((await withScenario('empty').state()).groups).toEqual([])
    expect((await withScenario('nonsense').state()).groups).toHaveLength(2) // 未知名按 normal
  })
  it('行为场景：down、2013；读一次（之后改 URL 不影响）', async () => {
    await expect(withScenario('down').state()).rejects.toBeInstanceOf(UnreachableError)
    await expect(withScenario('2013').state()).rejects.toMatchObject({ errCode: 2013 })
    // whoami 不受场景影响，登录照常
    await expect(withScenario('down').whoami()).resolves.toMatchObject({ roles: ['resumer'] })
  })
  it('flaky：第 1 次成功，第 2 次起不可达', async () => {
    const a = withScenario('flaky')
    await expect(a.state()).resolves.toMatchObject({ audit_degraded: false })
    await expect(a.state()).rejects.toBeInstanceOf(UnreachableError)
    await expect(a.state()).rejects.toBeInstanceOf(UnreachableError)
  })
  it('slow：延迟后返回', async () => {
    vi.useFakeTimers()
    const p = withScenario('slow').state()
    await vi.advanceTimersByTimeAsync(SLOW_MS)
    await expect(p).resolves.toMatchObject({ audit_degraded: false })
    vi.useRealTimers()
  })
})
