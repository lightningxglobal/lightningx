import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import type { SubsystemHealth, SubsystemItem, SubsystemRegistration, SubsystemRegistrationMember } from '../../api/generated/adminApi.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { stateNormal } from '../../api/mock/fixtures.ts'
import { LOCALE_STORAGE_KEY } from '../../shared/i18n/index.ts'
import { baseApi, mountApp } from '../../test-utils.ts'
import { regBySource, registrationView, sourceOf } from './subsystemModel.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
})

const TOKEN = 'mock:risk-reader'
const AT = new Date().toISOString()
const AGO = new Date(Date.now() - 120_000).toISOString()
const h = (status: SubsystemHealth['status'], extra: Partial<SubsystemHealth> = {}): SubsystemHealth => ({ status, reasons: [], checked_at: AT, ...extra })
const rm = (member: string, state: SubsystemRegistrationMember['state'], base: string): SubsystemRegistrationMember => ({ member, state, health_base: base, first_registered_at: AGO, last_registered_at: AGO })
const reg = (state: SubsystemRegistration['state'], members: SubsystemRegistrationMember[] = []): SubsystemRegistration => ({ state, members })
const item = (id: string, registration?: SubsystemRegistration, health?: SubsystemHealth): SubsystemItem => ({
  id,
  name: `名-${id}`,
  configured: true,
  state: 'readonly',
  readonly: true,
  ...(health ? { health } : {}),
  ...(registration ? { registration } : {}),
})

async function open(subsystems: SubsystemItem[]) {
  const m = createMockApi(() => TOKEN)
  const api: AdminApi = { ...baseApi, whoami: m.whoami, state: async () => structuredClone(stateNormal), listSubsystems: async () => ({ subsystems }) }
  const mounted = await mountApp('/subsystems', { token: TOKEN, api })
  await vi.waitFor(() => expect(mounted.wrapper.find('[data-testid="subsystems-loading"]').exists()).toBe(false))
  await flushPromises()
  return mounted
}

describe('subsystemModel：注册', () => {
  it('sourceOf 取 host:port；解析不了的去掉协议头原样返回', () => {
    expect(sourceOf('http://127.0.0.1:8101')).toBe('127.0.0.1:8101')
    expect(sourceOf('https://10.0.0.5:8091/')).toBe('10.0.0.5:8091')
    expect(sourceOf('http://bad host')).toBe('bad host')
  })
  it('registrationView：静态行（没有 registration）给 null；成员文本过 cleanText；未知的行状态按未注册', () => {
    expect(registrationView(item('matcherd'))).toBeNull()
    const v = registrationView(item('mdsd', reg('lost', [rm('a\u0000', 'lost', 'http://127.0.0.1:8101\u001b')])))
    expect(v).toEqual({ state: 'lost', members: [{ member: 'a�', state: 'lost', base: 'http://127.0.0.1:8101�', source: '127.0.0.1:8101', last: AGO }] })
    expect(registrationView(item('x', { state: 'future', members: [] } as unknown as SubsystemRegistration))?.state).toBe('unregistered')
    expect(registrationView(item('y', { state: 'registered' } as unknown as SubsystemRegistration))?.members).toEqual([])
  })
  it('regBySource 按地址建索引；null 给空表', () => {
    expect(regBySource(null)).toEqual({})
    const v = registrationView(item('mdsd', reg('registered', [rm('a', 'registered', 'http://127.0.0.1:8101'), rm('b', 'registered', 'http://127.0.0.1:8102')])))
    expect(Object.keys(regBySource(v))).toEqual(['127.0.0.1:8101', '127.0.0.1:8102'])
    expect(regBySource(v)['127.0.0.1:8102']?.member).toBe('b')
  })
})

describe('子系统页：注册', () => {
  it('四种行状态的文字；失联与未注册带说明；已注册不带说明', async () => {
    const { wrapper: w } = await open([
      item('gatewayd', reg('registered', [rm('0', 'registered', 'http://127.0.0.1:8082')]), h('ok', { source: '127.0.0.1:8082' })),
      item('pubgatewayd', reg('awaiting', [rm('0', 'awaiting', 'http://127.0.0.1:8093')]), h('ok', { source: '127.0.0.1:8093' })),
      item('redisrelayd', reg('lost', [rm('0', 'lost', 'http://127.0.0.1:8121')]), h('down', { source: '127.0.0.1:8121', probe_error: 'unreachable' })),
      item('accountd', reg('unregistered')),
    ])
    const st = (id: string) => w.find(`[data-testid="reg-${id}"]`)
    expect(st('gatewayd').attributes('data-state')).toBe('registered')
    expect(w.find('[data-testid="reg-state-gatewayd"]').text()).toContain('已注册')
    expect(w.find('[data-testid="reg-note-gatewayd"]').exists()).toBe(false)
    expect(w.find('[data-testid="reg-state-pubgatewayd"]').text()).toContain('待续报')
    expect(w.find('[data-testid="reg-note-pubgatewayd"]').text()).toContain('上次注册的记录')
    expect(w.find('[data-testid="reg-state-redisrelayd"]').text()).toContain('失联')
    expect(w.find('[data-testid="reg-note-redisrelayd"]').text()).toContain('进程可能仍在运行')
    expect(w.find('[data-testid="reg-note-redisrelayd"]').text()).toContain('最后所知地址探测')
    // 失联的行照样显示按最后所知地址探测到的健康
    expect(w.find('[data-testid="health-redisrelayd"]').attributes('data-status')).toBe('down')
    expect(w.find('[data-testid="reg-state-accountd"]').text()).toContain('未注册')
    expect(w.find('[data-testid="reg-note-accountd"]').text()).toContain('没有任何成员来注册过')
    // 未注册的行没有成员表，也没有健康
    expect(w.find('[data-testid="reg-members-accountd"]').exists()).toBe(false)
    expect(w.find('[data-testid="health-accountd"]').exists()).toBe(false)
  })

  it('成员表：成员名、各自的状态、注册地址（长值缩短，完整值在 title 与 aria-label 里）、最近注册时间', async () => {
    const { wrapper: w } = await open([
      item('mdsd', reg('lost', [rm('a', 'registered', 'http://127.0.0.1:8101'), rm('b', 'lost', 'http://h:80')]), h('degraded', {
        members: [
          { source: '127.0.0.1:8101', status: 'ok', reasons: [] },
          { source: 'h:80', status: 'down', reasons: [] },
        ],
      })),
    ])
    expect(w.find('[data-testid="reg-members-mdsd"]').findAll('tbody tr')).toHaveLength(2)
    const a = w.find('[data-testid="reg-member-mdsd-a"]')
    const b = w.find('[data-testid="reg-member-mdsd-b"]')
    expect(a.attributes('data-state')).toBe('registered')
    expect(a.text()).toContain('已注册')
    expect(b.attributes('data-state')).toBe('lost')
    expect(b.text()).toContain('失联')
    const short = a.find('span.short')
    expect(short.text()).toBe('http://1…8101')
    expect(short.attributes('title')).toBe('http://127.0.0.1:8101')
    expect(short.attributes('aria-label')).toBe('http://127.0.0.1:8101')
    expect(b.find('span.short').exists()).toBe(false)
    expect(b.text()).toContain('http://h:80')
    const last = a.findAll('td')[3]!
    expect(last.text()).toContain('2')
    expect(last.attributes('title')).toMatch(/\d{4}/)
  })

  it('健康成员按地址（source）对上注册成员，不按位置', async () => {
    // registration lists a then b; health lists b's address first and one address nobody registered
    const { wrapper: w } = await open([
      item('riskd', reg('lost', [rm('0', 'registered', 'http://127.0.0.1:8181'), rm('1', 'lost', 'http://127.0.0.1:8182')]), h('degraded', {
        members: [
          { source: '127.0.0.1:8182', status: 'down', reasons: [] },
          { source: '127.0.0.1:8181', status: 'ok', reasons: [] },
          { source: '127.0.0.1:9999', status: 'unknown', reasons: [] },
        ],
      })),
    ])
    const t0 = w.find('[data-testid="health-member-reg-riskd-0"]')
    expect(t0.attributes('data-state')).toBe('lost')
    expect(t0.text()).toBe('成员 1 · 失联')
    expect(w.find('[data-testid="health-member-reg-riskd-1"]').text()).toBe('成员 0 · 已注册')
    expect(w.find('[data-testid="health-member-reg-riskd-2"]').exists()).toBe(false)
  })

  it('静态行（撮合成员）没有注册块；全是静态行时不显示图例', async () => {
    const matcherd = item('matcherd', undefined, h('ok', { members: [{ source: '127.0.0.1:29006', status: 'ok', reasons: [] }] }))
    const { wrapper: w } = await open([matcherd])
    expect(w.find('[data-testid="health-matcherd"]').exists()).toBe(true)
    expect(w.find('[data-testid="reg-matcherd"]').exists()).toBe(false)
    expect(w.find('[data-testid="health-member-reg-matcherd-0"]').exists()).toBe(false)
    expect(w.find('[data-testid="reg-legend"]').exists()).toBe(false)
  })

  it('图例解释四种状态：失联不等于进程停了，未注册是应有而从没来过', async () => {
    const { wrapper: w } = await open([item('matcherd', undefined, h('ok')), item('gatewayd', reg('registered', [rm('0', 'registered', 'http://127.0.0.1:8082')]), h('ok'))])
    const legend = w.find('[data-testid="reg-legend"]')
    expect(legend.findAll('dt').map((d) => d.text().slice(1))).toEqual(['已注册', '待续报', '失联', '未注册'])
    expect(w.find('[data-testid="reg-legend-lost"]').text()).toBe('租期内没有收到续报——进程可能仍在运行；下面的健康是按最后所知地址探测的结果。')
    expect(w.find('[data-testid="reg-legend-unregistered"]').text()).toBe('名单里应有这一项，但自有记录以来没有任何成员来注册过。')
  })

  it('注册方自报的成员名与地址按纯文本渲染', async () => {
    const evil = '<img src=x onerror=alert(1)>'
    const { wrapper: w } = await open([item('gatewayd', reg('registered', [rm(evil, 'registered', `http://h/${evil}`)]), h('ok'))])
    expect(document.body.querySelector('img')).toBeNull()
    expect(w.find('[data-testid="reg-members-gatewayd"]').text()).toContain(evil)
  })

  it('英文界面', async () => {
    localStorage.setItem(LOCALE_STORAGE_KEY, 'en')
    const { wrapper: w } = await open([item('redisrelayd', reg('lost', [rm('0', 'lost', 'http://127.0.0.1:8121')]), h('ok', { source: '127.0.0.1:8121' })), item('accountd', reg('unregistered'))])
    expect(w.find('[data-testid="reg-state-redisrelayd"]').text()).toContain('Lost')
    expect(w.find('[data-testid="reg-note-redisrelayd"]').text()).toContain('the process may still be running')
    expect(w.find('[data-testid="reg-legend-unregistered"]').text()).toContain('no member has registered since this record began')
  })
})
