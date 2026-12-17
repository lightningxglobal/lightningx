import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { UnreachableError, type AdminApi } from '../api/client.ts'
import { createMockApi } from '../api/mock/index.ts'
import { stateAllBad, stateAuditDegraded, stateGroupUnreachable, stateNormal, statePlatformHalt, stateWithLate } from '../api/mock/fixtures.ts'
import type { StateResponse } from '../api/types.ts'
import { baseApi, mountApp } from '../test-utils.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
})

async function status(token: string, state: () => Promise<StateResponse>, noPerms = false) {
  const whoami = noPerms ? async () => ({ operator: 'nobody', roles: [], permissions: [], features: [], source_restricted: false, source: 'file' as const }) : createMockApi(() => token).whoami
  const api: AdminApi = { ...baseApi, whoami, state }
  const { wrapper, router } = await mountApp('/forbidden', { token, api })
  await flushPromises()
  const el = wrapper.find('[data-testid="global-status"]')
  return { el, wrapper, router }
}

describe('全局状态条', () => {
  it('正常：绿色、就绪数、最后刷新时间；点击进总览', async () => {
    const { el, router } = await status('mock:resumer', async () => structuredClone(stateNormal))
    expect(el.text()).toMatch(/风控组 2\/2 就绪\s+\d{2}:\d{2}:\d{2}/)
    expect(el.attributes('data-tone')).toBe('ok')
    await el.trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.path).toBe('/'))
  })

  it.each([
    ['late', stateWithLate, '1 条迟到'],
    ['audit_degraded', stateAuditDegraded, '审计降级'],
    ['unreachable 组', stateGroupUnreachable, '风控组 1/2 就绪'],
    ['平台停止', statePlatformHalt, '平台停止'],
  ])('%s：变红', async (_n, s, text) => {
    const { el } = await status('mock:resumer', async () => structuredClone(s))
    expect(el.attributes('data-tone')).toBe(text === '平台停止' ? 'warn' : 'bad')
    expect(el.text()).toContain(text)
  })

  it('只有个别合约停止（platform=false、instruments 非空）：同样是警示色', async () => {
    const st = structuredClone(stateNormal)
    st.groups[0] = {
      group: '1',
      status: 'ok',
      ready: true,
      state: 'open',
      trading_halt: { platform: false, count: '1', instruments: ['7'], overflow: false, gen: '2', scope: '7' },
    }
    const { el } = await status('mock:resumer', async () => st)
    expect(el.attributes('data-tone')).toBe('warn')
    expect(el.text()).toContain('部分合约停止')
  })

  it('只显示有数据的项：没有健康／异常／不可达／过期计数（要等 dashboardd），迟到是单独的红底胶囊', async () => {
    const { el } = await status('mock:resumer', async () => structuredClone(stateWithLate))
    for (const w of ['健康', '异常', '不可达', '过期']) expect(el.text()).not.toContain(w)
    expect(el.find('.chip.strong').text()).toContain('1 条迟到')
    expect(el.findAll('.chip').length).toBe(3) // 就绪、迟到、时间
  })

  it('按严重度排序：bad 类（迟到、审计降级、有组未就绪）在前，其次 warn（停止），最后 ok／时间；一项都不折叠、不丢', async () => {
    const { el } = await status('mock:resumer', async () => structuredClone(stateAllBad))
    const chips = el.findAll('.chip')
    const tones = chips.map((c) => (['t-bad', 't-warn', 't-ok', 't-grey'].find((k) => c.classes().includes(k)) ?? '').slice(2))
    expect(tones).toEqual([...tones].sort((a, b) => ['bad', 'warn', 'ok', 'grey'].indexOf(a) - ['bad', 'warn', 'ok', 'grey'].indexOf(b)))
    const text = chips.map((c) => c.text())
    expect(text.some((x) => x.includes('1 条迟到'))).toBe(true)
    expect(text.some((x) => x.includes('审计降级'))).toBe(true)
    expect(text.some((x) => x.includes('风控组 1/2 就绪'))).toBe(true)
    expect(text.some((x) => x.includes('平台停止'))).toBe(true)
    expect(tones.indexOf('warn')).toBeGreaterThan(tones.lastIndexOf('bad'))
    expect(tones[tones.length - 1]).toBe('grey') // 时间排最后
    expect(el.attributes('data-tone')).toBe('bad')
  })

  it('后台不可达：灰显「与后台失联」，不显示陈旧就绪', async () => {
    const { el } = await status('mock:resumer', async () => {
      throw new UnreachableError()
    })
    expect(el.text()).toContain('与后台失联')
    expect(el.attributes('data-tone')).toBe('grey')
  })

  it('尚未取到：尚无数据；无 state.read 权限：不订阅、尚无数据', async () => {
    const never = () => new Promise<StateResponse>(() => undefined)
    expect((await status('mock:resumer', never)).el.text()).toContain('尚无数据')
    let called = 0
    const { el } = await status('mock:resumer', async () => (called++, structuredClone(stateNormal)), true)
    expect(el.text()).toContain('尚无数据')
    expect(called).toBe(0)
  })
})
