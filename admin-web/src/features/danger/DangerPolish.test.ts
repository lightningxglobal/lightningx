import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { UnreachableError, type AdminApi } from '../../api/client.ts'
import type { GroupState } from '../../api/generated/adminApi.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { setApi, useApi } from '../../api/index.ts'
import { createMockMarketApi } from '../../api/mock/market.ts'
import { err } from '../../api/mock/writes.ts'
import type { MarketApi } from '../../api/market.ts'
import { resetUnresolved } from './unresolved.ts'
import { mountApp } from '../../test-utils.ts'

// 暂停／恢复对话框与公共表降级的小缺陷（2026-11-25 真浏览器走查）：合约符号文案与字段提示、必填提示与就绪文案、
// 恢复未暂停合约的前置提示、后台 422 落到合约字段、公共表被转给管理接口（401）时的降级文案。
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const BOTH = 'mock:emergency-stopper,resumer'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

const downMarket: MarketApi = {
  ticker: async () => {
    throw new UnreachableError()
  },
  instruments: async () => {
    throw new UnreachableError()
  },
}

async function open(o: { market?: MarketApi; api?: AdminApi } = {}) {
  sessionStorage.clear()
  resetUnresolved()
  const m = await mountApp('/trading', { token: BOTH, ...(o.api ? { api: o.api } : {}), ...(o.market ? { market: o.market } : { market: createMockMarketApi(null) }) })
  await vi.waitFor(() => expect(has(m.wrapper, 'status-group-1') || has(m.wrapper, 'status-read-failed')).toBe(true))
  await flushPromises()
  return m
}
const textarea = (w: W) => w.get('[data-testid="field-reason"] textarea')
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)
const typed = (w: W, word: string) => input(w, 'danger-confirm-input').setValue(word)

describe('合约字段说的是「合约符号」，不是合约号', () => {
  it('列表读不到、手工输入：标签与提示写符号（BTC_USDT）；填 10 前端就拦住并说明', async () => {
    const { wrapper: w } = await open({ market: downMarket })
    await q(w, 'open-haltInstrument').trigger('click')
    await flushPromises()
    const field = q(w, 'field-instrument')
    expect(field.text()).toContain('合约符号（如 BTC_USDT）')
    expect(field.text()).toContain('不是合约号')
    await input(w, 'field-instrument').setValue('10')
    expect(field.text()).toContain('合约符号格式不对')
    await input(w, 'field-instrument').setValue('BTC_USDT')
    expect(field.text()).not.toContain('合约符号格式不对')
  })
})

describe('必填项与就绪文案', () => {
  it('原因留空：键入确认词后字段旁报「请填写原因」，就绪文案不再说「可以提交」，提交钮禁用；填上后一致', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-haltInstrument').trigger('click')
    await flushPromises()
    expect(q(w, 'field-reason').text()).toContain('必填')
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    await input(w, 'field-ref').setValue('INC-1')
    await typed(w, 'BTC_USDT')
    const note = () => q(w, 'danger-confirm-input').element.parentElement?.textContent ?? ''
    expect(q(w, 'field-reason').text()).toContain('请填写原因')
    expect(note()).toContain('还有必填项没填好')
    expect(note()).not.toContain('已输入，可以提交')
    expect(q(w, 'danger-submit').attributes('disabled')).toBeDefined()
    await textarea(w).setValue('演练')
    expect(note()).toContain('已输入，可以提交')
    expect(q(w, 'danger-submit').attributes('disabled')).toBeUndefined()
  })
})

describe('恢复一个本来就没暂停的合约', () => {
  it('公共表显示它在交易中：给「当前未暂停」提示；已暂停的合约没有这条提示；表读不到不下判断', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    expect(q(w, 'resume-not-halted').text()).toContain('当前未暂停')
    await w.get('[data-testid="field-instrument"] select').setValue('BNB_USDT') // 公共表里是 HALTED
    expect(has(w, 'resume-not-halted')).toBe(false)
  })
  it('被风控组暂停的合约公共表仍显示交易中：状态读口说它已暂停 → 没有「未暂停」提示；读不到状态 → 不判断', async () => {
    const base = createMockApi(() => BOTH)
    const grp = (g: string, ids: string[]) => ({ group: g, status: 'ok' as const, ready: true, trading_halt: { platform: false, count: String(ids.length), instruments: ids, overflow: false, gen: '1', scope: 'instrument' as const } })
    const api = (groups: GroupState[]): AdminApi => ({ ...base, state: async () => ({ audit_degraded: false, groups, pending: [] }) })
    // BTC_USDT 的合约号是 1
    let m = await open({ api: api([grp('1', ['1']), grp('2', ['1'])]) })
    await q(m.wrapper, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    await m.wrapper.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    expect(has(m.wrapper, 'resume-not-halted')).toBe(false)
    m.wrapper.unmount()
    m = await open({ api: api([grp('1', ['1']), { group: '2', status: 'unreachable' }]) })
    await q(m.wrapper, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    await m.wrapper.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    expect(has(m.wrapper, 'resume-not-halted')).toBe(false)
  })
  it('公共表读不到：不判断', async () => {
    const { wrapper: w } = await open({ market: downMarket })
    await q(w, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    await input(w, 'field-instrument').setValue('BTC_USDT')
    expect(has(w, 'resume-not-halted')).toBe(false)
  })
})

describe('合约目录行的暂停／继续按钮看风控暂停清单', () => {
  it('公共表显示交易中、但所有风控组都已暂停它：给「继续交易」，不给「暂停交易」；没被暂停的相反', async () => {
    const base = createMockApi(() => BOTH)
    const grp = (g: string, ids: string[]) => ({ group: g, status: 'ok' as const, ready: true, trading_halt: { platform: false, count: String(ids.length), instruments: ids, overflow: false, gen: '1', scope: 'instrument' as const } })
    const api: AdminApi = { ...base, state: async () => ({ audit_degraded: false, groups: [grp('1', ['3']), grp('2', ['3'])], pending: [] }) }
    sessionStorage.clear()
    resetUnresolved()
    const m = await mountApp('/instruments', { token: BOTH, api })
    await vi.waitFor(() => expect(has(m.wrapper, 'catalog-row-ETH_USDT')).toBe(true))
    await flushPromises()
    expect(has(m.wrapper, 'open-resume-ETH_USDT')).toBe(true)
    expect(has(m.wrapper, 'open-halt-ETH_USDT')).toBe(false)
    expect(has(m.wrapper, 'open-halt-BTC_USDT')).toBe(true)
    expect(has(m.wrapper, 'open-resume-BTC_USDT')).toBe(false)
  })
  it('整个平台暂停时，目录行不给按合约的继续／暂停判断', async () => {
    const base = createMockApi(() => BOTH)
    const g = (n: string) => ({ group: n, status: 'ok' as const, ready: true, trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '1', scope: 'all' as const } })
    const api: AdminApi = { ...base, state: async () => ({ audit_degraded: false, groups: [g('1'), g('2')], pending: [] }) }
    sessionStorage.clear()
    resetUnresolved()
    const m = await mountApp('/instruments', { token: BOTH, api })
    await vi.waitFor(() => expect(has(m.wrapper, 'catalog-row-ETH_USDT')).toBe(true))
    await flushPromises()
    expect(has(m.wrapper, 'open-resume-ETH_USDT')).toBe(false)
    expect(has(m.wrapper, 'open-halt-ETH_USDT')).toBe(true)
  })
})

describe('实时交易状态以风控暂停清单为准', () => {
  const grp = (g: string, ids: string[]) => ({ group: g, status: 'ok' as const, ready: true, trading_halt: { platform: false, count: String(ids.length), instruments: ids, overflow: false, gen: '1', scope: 'instrument' as const } })
  const withState = (groups: GroupState[]): AdminApi => ({ ...createMockApi(() => BOTH), state: async () => ({ audit_degraded: false, groups, pending: [] }) })
  const catalog = async (groups: GroupState[]) => {
    sessionStorage.clear()
    resetUnresolved()
    const m = await mountApp('/instruments', { token: BOTH, api: withState(groups) })
    await vi.waitFor(() => expect(has(m.wrapper, 'catalog-row-ETH_USDT')).toBe(true))
    await flushPromises()
    return m.wrapper
  }
  it('目录行：公共表说交易中、清单里有它 → 已暂停；清单没有 → 交易中；部分组 → 部分暂停；都没有来源注', async () => {
    let w = await catalog([grp('1', ['3']), grp('2', ['3'])])
    expect(q(w, 'catalog-trading-ETH_USDT').text()).toContain('已暂停')
    expect(q(w, 'catalog-trading-BTC_USDT').text()).toContain('交易中')
    expect(has(w, 'catalog-trading-src-ETH_USDT')).toBe(false)
    expect(has(w, 'catalog-trading-src-BTC_USDT')).toBe(false)
    w.unmount()
    w = await catalog([grp('1', ['3']), grp('2', [])])
    expect(q(w, 'catalog-trading-ETH_USDT').text()).toContain('部分风控组已暂停')
  })
  it('读不到清单（有组读不到）：回退公共表并标注来源', async () => {
    const w = await catalog([grp('1', ['3']), { group: '2', status: 'unreachable' }])
    expect(q(w, 'catalog-trading-ETH_USDT').text()).toContain('交易中')
    expect(q(w, 'catalog-trading-src-ETH_USDT').text()).toContain('来源：公共表，不含风控暂停')
  })
  it('整个平台暂停：交易中的合约显示已暂停', async () => {
    const g = (n: string) => ({ group: n, status: 'ok' as const, ready: true, trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '1', scope: 'all' as const } })
    const w = await catalog([g('1'), g('2')])
    expect(q(w, 'catalog-trading-BTC_USDT').text()).toContain('已暂停')
  })
  it('只有一个组平台暂停：目录行显示部分暂停，与下拉一致', async () => {
    const p = { group: '1', status: 'ok' as const, ready: true, trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '1', scope: 'all' as const } }
    const w = await catalog([p, grp('2', [])])
    expect(q(w, 'catalog-trading-BTC_USDT').text()).toContain('部分风控组已暂停')
  })
  it('交易控制下拉：同样以清单为准；读不到时标注来源', async () => {
    let m = await open({ api: withState([grp('1', ['1']), grp('2', ['1'])]) })
    await q(m.wrapper, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    const opt = () => m.wrapper.get('[data-testid="field-instrument"] select option[value="BTC_USDT"]').text()
    expect(opt()).toContain('已暂停')
    expect(opt()).not.toContain('HALTED')
    expect(m.wrapper.get('[data-testid="field-instrument"] select option[value="BNB_USDT"]').text()).toBe('BNB_USDT · 已暂停') // 公共表自己说 HALTED，也不露英文状态词
    m.wrapper.unmount()
    m = await open({ api: withState([grp('1', ['1']), { group: '2', status: 'unreachable' }]) })
    await q(m.wrapper, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    expect(opt()).toContain('来源：公共表，不含风控暂停')
  })
})

describe('恢复成功后不再重判前置提示', () => {
  it('提交前有「当前未暂停」提示的情形：结果出来后提示消失', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-resumeInstrument').trigger('click')
    await flushPromises()
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    expect(has(w, 'resume-not-halted')).toBe(true)
    await input(w, 'field-ref').setValue('INC-1')
    await textarea(w).setValue('演练')
    await typed(w, 'BTC_USDT')
    await q(w, 'danger-submit').trigger('click')
    await flushPromises()
    expect(has(w, 'danger-result')).toBe(true)
    expect(has(w, 'resume-not-halted')).toBe(false)
  })
})

describe('后台对合约符号答 422', () => {
  it('提示落在合约字段上，且说明没有发出任何指令', async () => {
    const m = await open()
    setApi({
      ...useApi(),
      tradingHalt: async () => {
        throw err(422, 1001, 'invalid')
      },
    })
    const w = m.wrapper
    await q(w, 'open-haltInstrument').trigger('click')
    await flushPromises()
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    await input(w, 'field-ref').setValue('INC-2')
    await textarea(w).setValue('演练')
    await typed(w, 'BTC_USDT')
    await q(w, 'danger-submit').trigger('click')
    await vi.waitFor(() => expect(q(w, 'field-instrument').text()).toContain('后台没有接受这个合约符号'))
    expect(q(w, 'field-instrument').text()).toContain('没有发出任何指令')
  })
  it('后台的 422 原因词（如已登记还没上币）原样跟在提示后面', async () => {
    const m = await open()
    setApi({
      ...useApi(),
      tradingHalt: async () => {
        throw err(422, 1001, 'unknown instrument "BTC_USDT": it is registered but not listed yet')
      },
    })
    const w = m.wrapper
    await q(w, 'open-haltInstrument').trigger('click')
    await flushPromises()
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    await input(w, 'field-ref').setValue('INC-2')
    await textarea(w).setValue('演练')
    await typed(w, 'BTC_USDT')
    await q(w, 'danger-submit').trigger('click')
    await vi.waitFor(() => expect(q(w, 'field-instrument').text()).toContain('后台说：unknown instrument "BTC_USDT": it is registered but not listed yet'))
  })
})

describe('改价的 422 不乱指合约字段', () => {
  it('设结算价被后台答 422：合约字段上没有「不认这个合约符号」的提示', async () => {
    sessionStorage.clear()
    resetUnresolved()
    const m = await mountApp('/pricing?open=setSettlement&instrument=BTC_USDT', { token: 'mock:settler', market: createMockMarketApi(null) })
    await vi.waitFor(() => expect(has(m.wrapper, 'danger-submit')).toBe(true))
    setApi({
      ...useApi(),
      settlementPrice: async () => {
        throw err(422, 1001, 'invalid')
      },
    })
    const w = m.wrapper
    await w.get('[data-testid="field-price"] input').setValue('100')
    await input(w, 'field-ref').setValue('INC-3')
    await textarea(w).setValue('演练')
    await typed(w, 'BTC_USDT')
    await q(w, 'danger-submit').trigger('click')
    await vi.waitFor(() => expect(w.text()).toContain('参数无效'))
    expect(q(w, 'field-instrument').exists() ? q(w, 'field-instrument').text() : '').not.toContain('后台没有接受这个合约符号')
    expect(w.text()).not.toContain('后台没有接受这个合约符号')
  })
})

describe('公共表被转给了管理接口（401／2013）', () => {
  it('合约页给「公共行情网关不可达或未配置」，不写「后台报错 2013」', async () => {
    history.replaceState({}, '', '/')
    const market: MarketApi = {
      ticker: async () => {
        throw err(401, 2013, 'auth failed')
      },
      instruments: async () => {
        throw err(401, 2013, 'auth failed')
      },
    }
    const m = await mountApp('/instruments', { token: BOTH, market })
    await vi.waitFor(() => expect(m.wrapper.text()).toContain('公共行情网关不可达或未配置'))
    expect(m.wrapper.text()).not.toContain('2013')
  })
})
