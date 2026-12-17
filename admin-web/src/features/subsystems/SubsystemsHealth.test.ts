import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ApiError, UnreachableError, type AdminApi } from '../../api/client.ts'
import type { SubsystemHealth, SubsystemItem } from '../../api/generated/adminApi.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { stateNormal } from '../../api/mock/fixtures.ts'
import { LOCALE_STORAGE_KEY } from '../../shared/i18n/index.ts'
import { acquireSource, releaseSource } from '../../shared/refresh/dataSource.ts'
import { baseApi, mountApp } from '../../test-utils.ts'
import { cleanText, countHealth, relativeTime, shortValue } from './health.ts'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
})

const TOKEN = 'mock:risk-reader'
const AT = new Date().toISOString()
const item = (id: string, health?: SubsystemHealth, extra: Partial<SubsystemItem> = {}): SubsystemItem => ({ id, name: `名-${id}`, configured: true, state: 'running', ...(health ? { health } : {}), ...extra })
const h = (status: SubsystemHealth['status'], extra: Partial<SubsystemHealth> = {}): SubsystemHealth => ({ status, reasons: [], checked_at: AT, ...extra })

function apiWith(list: () => Promise<{ subsystems: SubsystemItem[] }>): AdminApi {
  const m = createMockApi(() => TOKEN)
  return { ...baseApi, whoami: m.whoami, state: async () => structuredClone(stateNormal), listSubsystems: list }
}
async function open(subsystems: SubsystemItem[] | (() => Promise<{ subsystems: SubsystemItem[] }>), path = '/subsystems') {
  const list = typeof subsystems === 'function' ? subsystems : async () => ({ subsystems })
  const m = await mountApp(path, { token: TOKEN, api: apiWith(list) })
  try {
    await vi.waitFor(() => expect(m.wrapper.find('[data-testid="subsystems-loading"]').exists()).toBe(false))
    await flushPromises()
    return m
  } catch (error) {
    m.wrapper.unmount()
    throw error
  }
}

describe('health.ts', () => {
  it('cleanText 把控制字符换成占位符，普通字符（含中文、制表之外的可见符号）不动', () => {
    expect(cleanText('a\u0000b\u001b[31mc\u007fd\u0085')).toBe('a�b�[31mc�d�')
    expect(cleanText('正常 ok <b>')).toBe('正常 ok <b>')
  })
  it('countHealth 只数已配置且探测到的；unknown 不算故障', () => {
    const c = countHealth([item('a', h('down')), item('b', h('degraded')), item('c', h('unknown', { probe_error: 'timeout' })), item('d', h('ok')), item('e'), item('f', h('down'), { configured: false })])
    expect(c).toEqual({ probed: 4, down: 1, degraded: 1, unknown: 1 })
  })
  it('shortValue：超过 16 个字符且没有空白的缩成头 8 尾 4，其余原样', () => {
    expect(shortValue('a'.repeat(8) + 'b'.repeat(52) + 'c'.repeat(4))).toBe('aaaaaaaa…cccc')
    expect(shortValue('0123456789abcdef')).toBe('0123456789abcdef')
    expect(shortValue('0123456789abcdefg')).toBe('01234567…defg')
    expect(shortValue('1521888')).toBe('1521888')
    expect(shortValue('leader since 2026-12-04T00:00:00Z')).toBe('leader since 2026-12-04T00:00:00Z')
  })
  it('relativeTime：坏时间给 null', () => {
    expect(relativeTime('nope', Date.now(), 'zh-CN')).toBeNull()
    expect(relativeTime(undefined, Date.now(), 'zh-CN')).toBeNull()
    expect(relativeTime(new Date(Date.now() - 120_000).toISOString(), Date.now(), 'zh-CN')).toContain('2')
  })
})

describe('子系统页：健康', () => {
  it('将总项和成员的检查时间统一显示为 UTC，缺失或无效时留空', async () => {
    const { wrapper: w } = await open([
      item('gatewayd', h('ok', { checked_at: '2026-12-07T11:04:05+11:00' })),
      item('accountd', h('unknown', { checked_at: '2026-12-07T11:04:05' })),
      item('matcherd', h('ok', { members: [{ source: 'm1', status: 'ok', reasons: [], checked_at: '2026-12-06T19:05:06-05:00' }] })),
    ])
    onTestFinished(() => w.unmount())
    expect(w.get('[data-testid="health-checked-gatewayd"] time').text()).toBe('2026-12-07 00:04:05 UTC')
    expect(w.get('[data-testid="health-checked-accountd"]').text()).toBe('—')
    expect(w.get('[data-testid="health-member-matcherd-0"] time').text()).toBe('2026-12-07 00:05:06 UTC')
  })

  it.each([['/subsystems', 'ctl-list-error'], ['/', 'health-matrix-error']])('页面 %s 刷新失败后保留上次成功获取时间和失败原因', async (path, errorId) => {
    let failed = false
    const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.UTC(2026, 11, 7, 0, 4, 6))
    onTestFinished(() => { clock.mockRestore() })
    const { wrapper: w } = await open(async () => {
      if (failed) throw new ApiError({ status: 503, errCode: 9001, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: '1000', requestId: 'r' })
      return { subsystems: [item('gatewayd', h('ok', { checked_at: '2026-12-07T11:04:05+11:00' }))] }
    }, path)
    onTestFinished(() => w.unmount())
    const source = acquireSource({ key: 'subsystems', fetch: async () => ({}), defaultIntervalMs: 5_000, minIntervalMs: 1_000, backoffMaxMs: 10_000 })
    onTestFinished(() => releaseSource('subsystems'))
    const time = () => w.get('[data-testid="health-last-fetch"]').text()
    expect(time()).toContain('2026-12-07 00:04:06 UTC')
    if (path === '/') expect(w.get('[data-testid="health-row-gatewayd"] time').text()).toBe('2026-12-07 00:04:05 UTC')
    failed = true
    clock.mockReturnValue(Date.UTC(2026, 11, 7, 0, 4, 9))
    await source.refresh()
    await flushPromises()
    expect(time()).toContain('2026-12-07 00:04:06 UTC')
    expect(w.get(`[data-testid="${errorId}"]`).text()).toMatch(/读不到|无法读取/)
  })

  it('checked_at 距今超过 15 秒显示「数据已过期」，新鲜的不显示', async () => {
    const { wrapper: w } = await open([
      item('gatewayd', h('ok', { checked_at: new Date(Date.now() - 60_000).toISOString() })),
      item('accountd', h('ok')),
    ])
    expect(w.find('[data-testid="health-stale-gatewayd"]').text()).toContain('数据已过期')
    expect(w.find('[data-testid="health-stale-accountd"]').exists()).toBe(false)
  })
  it('四种状态文字，since 缺省显示「—」，reasons 与 details 键值表', async () => {
    const { wrapper: w } = await open([
      item('gatewayd', h('ok', { since: new Date(Date.now() - 3_600_000).toISOString(), details: { instance: 'gw-1' } })),
      item('pubgatewayd', h('degraded', { reasons: ['中继落后', '重连中'], details: { lag: '3200' }, details_truncated: true })),
      item('accountd', h('down', { reasons: ['库不可用'] })),
      item('mdsd', h('unknown', { probe_error: 'not_supported' })),
    ])
    const t = (id: string) => w.find(`[data-testid="health-${id}"]`)
    expect(t('gatewayd').attributes('data-status')).toBe('ok')
    expect(t('gatewayd').text()).toContain('正常')
    expect(w.find('[data-testid="health-since-gatewayd"]').text()).not.toBe('—')
    expect(t('pubgatewayd').text()).toContain('降级')
    expect(w.find('[data-testid="health-since-pubgatewayd"]').text()).toBe('—')
    expect(w.find('[data-testid="health-reasons-pubgatewayd"]').findAll('li').map((x) => x.text())).toEqual(['中继落后', '重连中'])
    expect(w.find('[data-testid="health-details-pubgatewayd"]').text()).toContain('lag')
    expect(w.find('[data-testid="health-details-pubgatewayd"]').text()).toContain('3200')
    expect(w.find('[data-testid="health-truncated-pubgatewayd"]').exists()).toBe(true)
    expect(t('accountd').text()).toContain('不可用')
    expect(t('mdsd').text()).toContain('未知')
    expect(w.find('[data-testid="health-probe-error-mdsd"]').text()).toBe('暂不支持健康读口')
  })

  it('probe_error 具名文案', async () => {
    const names: Record<string, string> = { unreachable: '不可达', timeout: '超时', bad_response: '响应异常', unauthorized: '认证失败', not_supported: '暂不支持健康读口' }
    const { wrapper: w } = await open(Object.keys(names).map((k) => item(`s-${k}`, h('unknown', { probe_error: k as NonNullable<SubsystemHealth['probe_error']> }))))
    for (const [k, v] of Object.entries(names)) expect(w.find(`[data-testid="health-probe-error-s-${k}"]`).text()).toBe(v)
  })

  it('多成员：成员表各列各的状态，不合计；只读项没有暂停／继续按钮（即使有权限）', async () => {
    const { wrapper: w } = await open(
      [
        item('matcherd', h('degraded', { members: [{ source: '10.0.0.1:7101', status: 'ok', reasons: [] }, { source: '10.0.0.2:7101', status: 'degraded', reasons: ['落后'], details: { lag: '9' } }] }), { state: 'readonly', readonly: true }),
        item('gatewayd', h('ok')),
      ],
    )
    const m = w.find('[data-testid="health-members-matcherd"]')
    expect(m.findAll('tbody tr')).toHaveLength(2)
    expect(w.find('[data-testid="health-member-matcherd-0"]').attributes('data-status')).toBe('ok')
    expect(w.find('[data-testid="health-member-matcherd-1"]').text()).toContain('10.0.0.2:7101')
    expect(w.find('[data-testid="health-member-matcherd-1"]').text()).toContain('lag=9')
    expect(m.text()).toContain('不合计')
    expect(w.find('[data-testid="ctl-readonly-matcherd"]').text()).toContain('只读（复制状态，控制需走定序）')
    expect(w.find('[data-testid="ctl-pause-matcherd"]').exists()).toBe(false)
    expect(w.find('[data-testid="ctl-resume-matcherd"]').exists()).toBe(false)
  })

  it('后端文本按纯文本渲染：details／reasons／source 里的 HTML 是字面文本，控制字符被替换', async () => {
    const evil = '<img src=x onerror=alert(1)>'
    const { wrapper: w } = await open([
      item('gatewayd', h('degraded', { reasons: [evil, 'a\u0000b'], details: { [evil]: evil, k: 'x\u001by' } })),
      item('riskd', h('ok', { members: [{ source: evil, status: 'ok', reasons: [] }] }), { state: 'readonly', readonly: true }),
    ])
    expect(document.body.querySelector('img')).toBeNull()
    expect(w.find('[data-testid="health-gatewayd"] img').exists()).toBe(false)
    const reasons = w.find('[data-testid="health-reasons-gatewayd"]').text()
    expect(reasons).toContain(evil)
    expect(reasons).toContain('a�b')
    expect(w.find('[data-testid="health-details-gatewayd"]').text()).toContain(`${evil}`)
    expect(w.find('[data-testid="health-details-gatewayd"]').text()).toContain('x�y')
    expect(w.find('[data-testid="health-member-riskd-0"]').text()).toContain(evil)
  })

  it('摘要里的长值缩短、完整值在 title 与 aria-label 里；短值、刚好 16 个字符的值、带占位符的值原样', async () => {
    const digest = '9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08'
    const exact = '0123456789abcdef'
    const { wrapper: w } = await open([
      item('gatewayd', h('ok', { details: { authority_tail_prefix_digest: digest, position: '1521888', exact, ctl: 'x\u001by', long_ctl: `${digest}\u0000` } })),
      item('matcherd', h('ok', { members: [{ source: '10.0.0.1:7101', status: 'ok', reasons: [], details: { digest, seq: '1521888' } }] }), { state: 'readonly', readonly: true }),
    ])
    const dds = w.findAll('[data-testid="health-details-gatewayd"] dd')
    expect(dds.map((d) => d.text())).toEqual(['9f86d081…0a08', '1521888', exact, 'x�y', '9f86d081…a08�'])
    const short = dds[0]!.find('span.short')
    expect(short.attributes('title')).toBe(digest)
    expect(short.attributes('aria-label')).toBe(digest)
    expect(short.attributes('tabindex')).toBe('0')
    for (const i of [1, 2, 3]) expect(dds[i]!.find('span.short').exists()).toBe(false)
    expect(dds[4]!.find('span.short').attributes('title')).toBe(`${digest}�`)
    const memos = w.findAll('[data-testid="health-member-matcherd-0"] .memo')
    expect(memos.map((m) => m.text())).toEqual(['digest=9f86d081…0a08', 'seq=1521888'])
    expect(memos[0]!.attributes('title')).toBe(digest)
    expect(memos[1]!.attributes('title')).toBeUndefined()
  })

  it.each([
    ['zh-CN', '正在读取服务配置', '本部署未配置该服务的健康探测或进程控制', '健康探测'],
    ['en', 'Loading service configuration', 'This deployment has no health probe or process control configured for this service', 'health probes'],
  ])('shows the deployment configuration once the list is available (%s)', async (locale, loading, missing, probes) => {
    localStorage.setItem(LOCALE_STORAGE_KEY, locale)
    let resolveList!: (value: { subsystems: SubsystemItem[] }) => void
    const pending = new Promise<{ subsystems: SubsystemItem[] }>(resolve => { resolveList = resolve })
    const { wrapper: w } = await open(() => pending)
    try {
      const card = (id: string) => w.get(`[data-testid="sub-card-${id}"]`)
      expect(card('gateway').text()).toContain(loading)
      expect(card('gateway').attributes('data-health')).toBe('unknown')
      resolveList({ subsystems: [item('matcherd', h('ok'), { readonly: true, state: 'readonly' })] })
      await flushPromises()
      for (const id of ['gateway', 'publicGateway', 'account', 'relay']) {
        expect(card(id).text()).toContain(missing)
        expect(card(id).attributes('data-health')).toBe('notWired')
      }
      expect(card('matcher').attributes('data-health')).toBe('ready')
      expect(card('matcher').text()).not.toContain(missing)
      expect(w.get('[data-testid="subsystems-scope-note"]').text()).toContain(probes)
    } finally {
      w.unmount()
    }
  })

  it('keeps a denied configuration read distinct from an absent service', async () => {
    const { wrapper: w } = await open(async () => {
      throw new ApiError({ status: 403, errCode: 2014, errMsg: 'forbidden', retry: 'NO_RETRY', retryAfterMs: '0', requestId: 'r' })
    })
    try {
      expect(w.get('[data-testid="ctl-list-error"]').text()).toContain('state.read')
      expect(w.get('[data-testid="sub-card-account"]').text()).toContain('无法确认该服务的配置')
      expect(w.find('[data-testid="ctl-pause-accountd"]').exists()).toBe(false)
    } finally {
      w.unmount()
    }
  })

  it('出错路径：列表读不到时显示具名错误，不显示任何健康卡', async () => {
    const { wrapper: w } = await open(async () => {
      throw new UnreachableError()
    })
    expect(w.find('[data-testid="ctl-list-error"]').exists()).toBe(true)
    expect(w.get('[data-testid="sub-card-gateway"]').attributes('data-health')).toBe('unknown')
    expect(w.get('[data-testid="sub-card-gateway"]').text()).toContain('无法确认该服务的配置')
    expect(w.find('[data-testid="health-gatewayd"]').exists()).toBe(false)
  })
})

describe('总览：子系统健康矩阵与全局状态条', () => {
  const list = [item('gatewayd', h('ok')), item('pubgatewayd', h('degraded', { reasons: ['x'] })), item('accountd', h('down')), item('mdsd', h('unknown', { probe_error: 'not_supported' })), item('matcherd', h('ok', { members: [{ source: 'a:1', status: 'ok', reasons: [] }, { source: 'b:1', status: 'ok', reasons: [] }] }), { state: 'readonly', readonly: true })]

  it('主路径：每个已配置子系统一行，状态同色；成员数；原占位矩阵仍在', async () => {
    const { wrapper: w } = await open(list, '/')
    await vi.waitFor(() => expect(w.find('[data-testid="health-row-gatewayd"]').exists()).toBe(true))
    expect(w.find('[data-testid="health-row-gatewayd"]').text()).toContain('正常')
    expect(w.find('[data-testid="health-row-pubgatewayd"]').text()).toContain('降级')
    expect(w.find('[data-testid="health-row-accountd"]').text()).toContain('不可用')
    expect(w.find('[data-testid="health-row-mdsd"]').text()).toContain('暂不支持健康读口')
    expect(w.find('[data-testid="health-row-matcherd"]').text()).toContain('2 个成员')
    expect(w.find('[data-testid="health-row-matcherd"]').text()).toContain('只读')
    expect(w.find('[data-testid="site-matrix"]').exists()).toBe(true)
  })

  it('全局状态条：子系统不可用／降级数；unknown 不计', async () => {
    const { wrapper: w } = await open(list, '/')
    await vi.waitFor(() => expect(w.find('[data-testid="global-status"]').text()).toContain('1 个子系统不可用'))
    expect(w.find('[data-testid="global-status"]').text()).toContain('1 个子系统降级')
    expect(w.find('[data-testid="global-status"]').attributes('data-tone')).toBe('bad')
  })

  it('全部正常：状态条不出现子系统计数', async () => {
    const { wrapper: w } = await open([item('gatewayd', h('ok'))], '/')
    await vi.waitFor(() => expect(w.find('[data-testid="health-row-gatewayd"]').exists()).toBe(true))
    expect(w.find('[data-testid="global-status"]').text()).not.toContain('子系统')
  })

  it('出错路径：列表读不到 → 具名降级，不显示任何行，也不拿正常冒充', async () => {
    const { wrapper: w } = await open(async () => {
      throw new ApiError({ status: 503, errCode: 9001, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: '1000', requestId: 'r' })
    }, '/')
    await vi.waitFor(() => expect(w.find('[data-testid="health-matrix-error"]').exists()).toBe(true))
    expect(w.find('[data-testid="health-matrix-error"]').text()).toContain('读不到子系统健康列表')
    expect(w.findAll('[data-testid^="health-row-"]')).toHaveLength(0)
    expect(w.find('[data-testid="global-status"]').text()).not.toContain('子系统')
  })
})
