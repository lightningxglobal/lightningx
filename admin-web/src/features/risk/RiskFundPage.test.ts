import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { UnreachableError, type AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'
import { rawToDecimal } from './riskModel.ts'

// 与 mock 的 NOW（reads.ts）对齐：只冻结 Date，定时器与等待照常
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date('2026-11-23T01:00:05Z'))
})

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  vi.useRealTimers()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

const TOKEN = 'mock:risk-reader'
async function open(over: Partial<AdminApi> = {}, token = TOKEN, scenario?: string) {
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const base = createMockApi(() => token)
  const m = await mountApp('/risk', { token, api: { ...base, ...over } })
  await vi.waitFor(() => expect(m.wrapper.find('[data-testid="risk-loading"]').exists()).toBe(false))
  await flushPromises()
  return m
}

describe('rawToDecimal', () => {
  it('按精度插小数点，不经 Number', () => {
    expect(rawToDecimal('12500000123456', 6)).toBe('12500000.123456')
    expect(rawToDecimal('5', 6)).toBe('0.000005')
    expect(rawToDecimal('-5', 2)).toBe('-0.05')
    expect(rawToDecimal('9007199254740993', 0)).toBe('9007199254740993')
    expect(rawToDecimal('9007199254740993', 2)).toBe('90071992547409.93')
    expect(rawToDecimal('1.5', 2)).toBeNull()
    expect(rawToDecimal(undefined, 2)).toBeNull()
  })
})

describe('保险基金与对账页', () => {
  it('主路径：三种组状态；权益按精度；未知资产显示「—」而不是 0', async () => {
    const { wrapper: w } = await open()
    expect(w.find('[data-testid="risk-page"]').exists()).toBe(true)
    expect(w.find('[data-testid="fund-asset-1-USDT"]').text()).toContain('12,500,000.123456')
    expect(w.find('[data-testid="fund-asset-1-BTC"]').text()).toContain('—')
    expect(w.find('[data-testid="fund-asset-1-BTC"]').text()).toContain('无法计算')
    expect(w.find('[data-testid="fund-group-2"]').text()).toContain('无响应')
    expect(w.find('[data-testid="fund-group-2"]').text()).toContain('不是 0')
    expect(w.find('[data-testid="fund-group-3"]').text()).toContain('未配置')
    expect(w.find('[data-testid="risk-gaps"]').text()).toContain('当前账本历史')
    const movements = w.get('[data-testid="insurance-ledger"]').text()
    expect(movements).toContain('-0.12345')
    expect(movements).toContain('3/12/2')
    expect(movements).toContain('未记录')
  })

  it('对账：输入用户号后显示不一致与差异原因', async () => {
    const { wrapper: w } = await open()
    expect(w.find('[data-testid="reconcile-idle"]').exists()).toBe(true)
    await w.find('[data-testid="reconcile-user"] input').setValue('4243')
    await vi.waitFor(() => expect(w.find('[data-testid="reconcile-result"]').exists()).toBe(true), { timeout: 2000 })
    expect(w.find('[data-testid="reconcile-consistent"]').text()).toContain('不一致')
    expect(w.find('[data-testid="reconcile-account-9001"]').text()).toContain('身份已冻结，但账户没有被停止')
  })

  it('出错：riskFund 读不到给错误态', async () => {
    const { wrapper: w } = await open({
      riskFund: async () => {
        throw new UnreachableError()
      },
    })
    expect(w.find('[data-testid="risk-error"]').exists()).toBe(true)
  })

  it('无 risk.read 的角色进不了本页', async () => {
    const m = await mountApp('/risk', { token: 'mock:resumer', api: createMockApi(() => 'mock:resumer') })
    await flushPromises()
    expect(m.router.currentRoute.value.name).toBe('forbidden')
  })
})

const q = (w: { find: (s: string) => { exists(): boolean; text(): string } }, id: string) => w.find(`[data-testid="${id}"]`)
const ADMIN = 'mock:account-admin,risk-reader'

describe('风控读口区块', () => {
  it('主路径：标记价（按精度、过期警示）、强平（0＝全仓池）、资金费残留、卡住的预留', async () => {
    const { wrapper: w } = await open()
    await vi.waitFor(() => expect(q(w, 'mark-row-1').exists()).toBe(true))
    expect(q(w, 'mark-row-1').text()).toContain('65,123.45')
    expect(q(w, 'mark-row-6').text()).toContain('147.800')
    expect(q(w, 'mark-row-6').text()).toContain('标记价过期')
    expect(q(w, 'mark-row-1').text()).not.toContain('标记价过期')
    expect(q(w, 'liq-row-9002-0').text()).toContain('全仓池')
    expect(q(w, 'liq-row-9002-0').text()).toContain('卡住')
    expect(q(w, 'liq-row-9002-6').text()).toContain('进行中')
    expect(q(w, 'residue-row-USDT').text()).toContain('1.234567')
    expect(q(w, 'residue-row-USDT').text()).toContain('1, 3')
    expect(q(w, 'marks-asof').text()).toContain('riskd-g1')
  })

  it('换组：重读该组；没有数据的组写明没有，不是错误', async () => {
    const { wrapper: w } = await open()
    await vi.waitFor(() => expect(q(w, 'mark-row-1').exists()).toBe(true))
    await w.find('[data-testid="read-group"] select').setValue('2')
    await vi.waitFor(() => expect(q(w, 'mark-row-1').exists()).toBe(false))
    expect(q(w, 'mark-row-6').exists()).toBe(true)
    expect(q(w, 'stuck-empty').exists()).toBe(true)
    expect(q(w, 'residue-empty').exists()).toBe(true)
  })

  it('没有写档：不显示「重试强平」；有写档：每行都有', async () => {
    const a = await open()
    await vi.waitFor(() => expect(q(a.wrapper, 'liq-row-9002-0').exists()).toBe(true))
    expect(q(a.wrapper, 'liq-retry-9002-0').exists()).toBe(false)
    document.body.innerHTML = ''
    const b = await open({}, ADMIN)
    await vi.waitFor(() => expect(q(b.wrapper, 'liq-retry-9002-0').exists()).toBe(true))
    expect(q(b.wrapper, 'liq-retry-9003-3').exists()).toBe(true)
  })

  it('具名降级：不支持、无权、未知、未就绪、未配置各自写明；截断写「仅显示前 N 条」', async () => {
    const cases: [string, string, string][] = [
      ['reads-not-supported', 'marks-not_supported', '风控暂不支持该读口'],
      ['reads-unauthorized', 'liqs-unauthorized', '无权'],
      ['reads-unknown', 'residue-unknown', '未知'],
      ['reads-unavailable', 'stuck-unavailable', 'warming_up'],
      ['reads-not-configured', 'marks-not_configured', '未配置'],
      ['reads-truncated', 'marks-truncated', '仅显示前 5000 条'],
    ]
    for (const [sc, id, text] of cases) {
      document.body.innerHTML = ''
      const { wrapper: w } = await open({}, TOKEN, sc)
      await vi.waitFor(() => expect(q(w, id).exists(), `${sc} ${id}`).toBe(true))
      expect(q(w, id).text()).toContain(text)
    }
  })

  it('标记价显示精确到毫秒的 UTC 更新时间，时间不可用时保留过期提示', async () => {
    const base = createMockApi(() => TOKEN)
    const sourceTime = '2026-11-23T11:59:58.584+12:00'
    const { wrapper: w } = await open({
      riskMarkPrices: async (group) => ({
        ...await base.riskMarkPrices(group),
        items: [
          { instrument: '1', updated_at: sourceTime },
          { instrument: '2', updated_at: '2026-11-23T00:59:58.584', stale: true },
          { instrument: '3' },
          { instrument: '4', updated_at: '2026-02-30T12:00:00Z' },
          { instrument: '5', updated_at: '2026-11-23T24:00:00Z' },
        ],
      }),
    })
    await vi.waitFor(() => expect(q(w, 'mark-row-1').exists()).toBe(true))
    expect(q(w, 'read-marks').text()).toContain('更新时间（UTC）')
    const first = w.get('[data-testid="mark-row-1"] time')
    expect(first.text()).toBe('2026/11/22 23:59:58.584')
    expect(first.attributes('datetime')).toBe(sourceTime)
    expect(q(w, 'mark-row-1').text()).toContain('距上次更新已超过 60 秒')
    for (const id of ['2', '3', '4', '5']) {
      const row = w.get(`[data-testid="mark-row-${id}"]`)
      expect(row.get('td:last-child').text()).toContain('—')
      expect(row.find('time[datetime]').exists()).toBe(false)
    }
    expect(q(w, 'mark-row-2').text()).toContain('标记价过期')
  })

  it('出错：某个读口抛错只影响自己那一块', async () => {
    const { wrapper: w } = await open({
      riskMarkPrices: async () => {
        throw new UnreachableError()
      },
    })
    await vi.waitFor(() => expect(q(w, 'marks-error').exists()).toBe(true))
    expect(q(w, 'liq-row-9002-0').exists()).toBe(true)
  })

  it('没有 risk.read 的角色进不了本页（读口不发请求）', async () => {
    const m = await mountApp('/risk', { token: 'mock:account-admin', api: createMockApi(() => 'mock:account-admin') })
    await flushPromises()
    expect(m.router.currentRoute.value.name).toBe('forbidden')
  })
})

describe('强平重试', () => {
  async function start(w: Awaited<ReturnType<typeof open>>['wrapper'], account: string, inst: string) {
    await vi.waitFor(() => expect(q(w, `liq-retry-${account}-${inst}`).exists()).toBe(true))
    await w.get(`[data-testid="liq-retry-${account}-${inst}"]`).trigger('click')
    await flushPromises()
    await w.get('[data-testid="field-ref"] input').setValue('INC-7')
    await w.get('[data-testid="field-reason"] textarea').setValue('卡住的强平')
    await w.get('[data-testid="danger-confirm-input"] input').setValue(`${account}:${inst}`)
  }

  it('主路径：键入确认＝账户号:合约；请求体 instrument 是字符串；成功后清单重读，该行变进行中', async () => {
    const { wrapper: w } = await open({}, ADMIN)
    await start(w, '9002', '0')
    expect(w.get('[data-testid="retry-target"]').text()).toContain('全仓池')
    const body = w.get('[data-testid="danger-request"] pre').text()
    expect(body).toContain('"instrument": "0"')
    expect(body).toContain('"group": "1"')
    await w.get('[data-testid="danger-submit"]').trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').exists()).toBe(true))
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
    await vi.waitFor(() => expect(q(w, 'liq-row-9002-0').text()).toContain('进行中'))
  })

  it('键入的确认词不对时不能提交', async () => {
    const { wrapper: w } = await open({}, ADMIN)
    await start(w, '9002', '6')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('9002:0')
    expect(w.get('[data-testid="danger-submit"]').attributes('disabled')).toBeDefined()
  })

  it('出错：风控说没有在册强平（failed:unknown_request）→ 具名终局，不建议重试', async () => {
    const base = createMockApi(() => ADMIN)
    // 清单里还有这一行，但风控已经没有了（清单与风控之间的竞态）
    const api: AdminApi = { ...base, riskLiquidations: async (g, p, s) => base.riskLiquidations(g, p, s) }
    const m = await mountApp('/risk', { token: ADMIN, api: { ...api, retryLiquidation: async (a, b, o) => base.retryLiquidation(a, { ...b, instrument: '99' }, o) } })
    await flushPromises()
    await start(m.wrapper, '9002', '0')
    await m.wrapper.get('[data-testid="danger-submit"]').trigger('click')
    await vi.waitFor(() => expect(q(m.wrapper, 'result-liquidation_none').exists()).toBe(true))
    expect(q(m.wrapper, 'result-liquidation_none').text()).toContain('没有可重试的东西')
    expect(q(m.wrapper, 'danger-outcome').text()).toContain('unknown_request')
    expect(q(m.wrapper, 'danger-advice').text()).not.toContain('重放')
  })

  it('出错：结果未知（后台不可达）→ 同键重放核对', async () => {
    const base = createMockApi(() => ADMIN)
    const m = await mountApp('/risk', {
      token: ADMIN,
      api: {
        ...base,
        retryLiquidation: async () => {
          throw new UnreachableError()
        },
      },
    })
    await flushPromises()
    await start(m.wrapper, '9002', '0')
    await m.wrapper.get('[data-testid="danger-submit"]').trigger('click')
    await vi.waitFor(() => expect(q(m.wrapper, 'result-unreachable').exists()).toBe(true))
    expect(q(m.wrapper, 'danger-advice').text()).toContain('重放')
  })
})
