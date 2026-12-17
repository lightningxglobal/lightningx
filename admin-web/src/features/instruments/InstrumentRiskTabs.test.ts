import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { ApiError, type AdminApi } from '../../api/client.ts'
import { mapError } from '../../api/errors.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { err } from '../../api/mock/writes.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { mountApp } from '../../test-utils.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { BOOTSTRAP_CONFIRM } from './bootstrapForm.ts'
import CatalogResult from './CatalogResult.vue'

// 上币与修改风险参数共用的四页签表单（InstrumentRiskTabs）：页签语义与键盘、值跨页保留、徽标与提交禁用、永续／交割、上市与修改两种模式、
// 修改资金费的差异预览与请求体、错误词到文案、成功后刷新与待采用提示。mock 目录：已上币的合约带同一组参数（含资金费），USDT 精度 5。
const ADMIN = 'mock:instrument-admin'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)
const value = (w: W, id: string): string => (input(w, id).element as HTMLInputElement).value
const disabled = (w: W, id: string): boolean => (input(w, id).element as HTMLInputElement).disabled
const request = (w: W): string => w.get('[data-testid="danger-request"] pre').text()
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
const tab = (w: W, name: string) => w.get(`[role="tab"][id$="-tab-${name}"]`)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = ADMIN, scenario?: string, api?: AdminApi) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/instruments', { token, ...(api ? { api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-card')).toBe(true))
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-loading')).toBe(false))
  await flushPromises()
  return m
}
async function openList(w: W, symbol = 'REG_USDT') {
  await q(w, `open-list-${symbol}`).trigger('click')
  await flushPromises()
}
async function openEdit(w: W, symbol = 'BTC_USDT') {
  await q(w, `open-risk-edit-${symbol}`).trigger('click')
  await flushPromises()
}
async function fillCommon(w: W, word: string) {
  await input(w, 'field-ref').setValue('REL-90')
  await w.get('[data-testid="field-reason"] textarea').setValue('补资金费')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}

describe('四页签：页签语义与键盘', () => {
  it('tablist／tab／tabpanel：四页，每个页签管一个面板，选中的页签 aria-selected 且在 tab 序列里，其余 tabindex=-1', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    const list = w.get('[role="tablist"]')
    expect(list.attributes('aria-label')).toBe('合约风险参数分页')
    const tabs = w.findAll('[role="tab"]')
    expect(tabs.map((t) => t.text())).toEqual(['基本与可交易参数', '费率', '风控', '资金费'])
    expect(tabs.map((t) => t.attributes('aria-selected'))).toEqual(['true', 'false', 'false', 'false'])
    expect(tabs.map((t) => t.attributes('tabindex'))).toEqual(['0', '-1', '-1', '-1'])
    const panels = w.findAll('[role="tabpanel"]')
    expect(panels).toHaveLength(4)
    for (const t of tabs) {
      const panel = w.get(`#${t.attributes('aria-controls')}`)
      expect(panel.attributes('role')).toBe('tabpanel')
      expect(panel.attributes('aria-labelledby')).toBe(t.attributes('id'))
    }
    // 只有选中的页可见
    expect(w.get('[data-testid="tab-panel-basic"]').attributes('style') ?? '').not.toContain('display: none')
    expect(w.get('[data-testid="tab-panel-fees"]').attributes('style')).toContain('display: none')
  })

  it('键盘：← → Home End 切换页签并移动焦点', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    await tab(w, 'basic').trigger('keydown', { key: 'ArrowRight' })
    expect(tab(w, 'fees').attributes('aria-selected')).toBe('true')
    await tab(w, 'fees').trigger('keydown', { key: 'End' })
    expect(tab(w, 'funding').attributes('aria-selected')).toBe('true')
    await tab(w, 'funding').trigger('keydown', { key: 'ArrowRight' })
    expect(tab(w, 'basic').attributes('aria-selected')).toBe('true')
    await tab(w, 'basic').trigger('keydown', { key: 'ArrowLeft' })
    expect(tab(w, 'funding').attributes('aria-selected')).toBe('true')
    await tab(w, 'funding').trigger('keydown', { key: 'Home' })
    expect(tab(w, 'basic').attributes('aria-selected')).toBe('true')
  })

  it('在页之间来回切换，已填的值都在（含没动过的页）', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    await input(w, 'field-risk-maker_fee_bps').setValue('7')
    await input(w, 'field-risk-limit_band_bps').setValue('6000')
    await input(w, 'field-risk-funding-interest').setValue('-5')
    for (const name of ['fees', 'risk', 'funding', 'basic']) await tab(w, name).trigger('click')
    await tab(w, 'fees').trigger('click')
    expect(value(w, 'field-risk-maker_fee_bps')).toBe('7')
    await tab(w, 'risk').trigger('click')
    expect(value(w, 'field-risk-limit_band_bps')).toBe('6000')
    await tab(w, 'funding').trigger('click')
    expect(value(w, 'field-risk-funding-interest')).toBe('-5')
    await fillCommon(w, 'REG_USDT')
    expect(request(w)).toContain('"maker_fee_bps": 7')
    expect(request(w)).toContain('"interest": -5')
  })
})

describe('四页签：上市模式（可填）', () => {
  it('基本页放预填来源与目录里已登记的可交易参数（只读）；每个风险字段在对应页的面板里，且只在一个面板里', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    const basic = q(w, 'tab-panel-basic')
    expect(basic.find('[data-testid="risk-source"]').exists()).toBe(true)
    expect(q(w, 'risk-basic-tick').text()).toBe('0.01')
    expect(q(w, 'risk-basic-step').text()).toBe('0.001')
    expect(q(w, 'risk-basic-priceBand').text()).toBe('0.01 – 1000000')
    expect(q(w, 'risk-basic-tif').text()).toBe('15 / 3')
    expect(q(w, 'risk-basic-limitQty').text()).toBe('0.001 / 0.001 / 1000')
    expect(basic.findAll('input')).toHaveLength(0)
    const where = (id: string) => ['basic', 'fees', 'risk', 'funding'].filter((p) => q(w, `tab-panel-${p}`).find(`[data-testid="${id}"]`).exists())
    for (const f of ['maker_fee_bps', 'taker_fee_bps', 'liquidation_fee_bps']) expect(where(`field-risk-${f}`), f).toEqual(['fees'])
    for (const f of ['protection_band_bps', 'limit_band_bps', 'max_open_orders', 'max_order_notional', 'b0-max_notional', 'b0-im_bps', 'b1-mm_bps']) expect(where(`field-risk-${f}`), f).toEqual(['risk'])
    for (const f of ['interval_ms', 'interest', 'clamp_band', 'impact_margin_notional']) expect(where(`field-risk-funding-${f}`), f).toEqual(['funding'])
  })

  it('页签徽标是这一页的问题数，改好后消失；任一页有问题提交就禁用并列出哪几页', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    await fillCommon(w, 'REG_USDT')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    expect(w.findAll('[data-testid^="tab-badge-"]')).toHaveLength(0)
    expect(has(w, 'risk-tab-summary')).toBe(false)
    await input(w, 'field-risk-taker_fee_bps').setValue('1001')
    await input(w, 'field-risk-limit_band_bps').setValue('100') // 小于保护带
    await input(w, 'field-risk-max_open_orders').setValue('70000')
    await input(w, 'field-risk-funding-interval_ms').setValue('7000')
    expect(q(w, 'tab-badge-fees').text()).toBe('1')
    expect(q(w, 'tab-badge-risk').text()).toBe('2')
    expect(q(w, 'tab-badge-funding').text()).toBe('1')
    expect(has(w, 'tab-badge-basic')).toBe(false)
    // 读屏文字挂在页签名后面
    expect(tab(w, 'risk').text()).toContain('2 项需要修改')
    expect(q(w, 'risk-tab-summary').text()).toBe('提交已禁用，有问题的页：「费率」1 项、「风控」2 项、「资金费」1 项')
    expect(submit(w).attributes('disabled')).toBeDefined()
    // 问题在别的页上时，切到那一页看到具体字段错误
    await tab(w, 'funding').trigger('click')
    expect(q(w, 'field-risk-funding-interval_ms').text()).toContain('整除一天')
    await input(w, 'field-risk-funding-interval_ms').setValue('28800000')
    expect(has(w, 'tab-badge-funding')).toBe(false)
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-risk-taker_fee_bps').setValue('5')
    await input(w, 'field-risk-limit_band_bps').setValue('5000')
    await input(w, 'field-risk-max_open_orders').setValue('200')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    expect(w.findAll('[data-testid^="tab-badge-"]')).toHaveLength(0)
  })

  it('空白表单（没有可预填的来源）：动手之前徽标和汇总行不出现，提交仍禁用；动过之后才计数', async () => {
    const { wrapper: e } = await open(ADMIN, 'catalog-empty')
    await q(e, 'open-bootstrapCatalog').trigger('click')
    await flushPromises()
    await input(e, 'field-ref').setValue('GEN-1')
    await e.get('[data-testid="field-reason"] textarea').setValue('first catalog')
    await e.get('[data-testid="danger-confirm-input"] input').setValue(BOOTSTRAP_CONFIRM)
    await submit(e).trigger('click')
    await flushPromises()
    await vi.waitFor(() => expect(has(e, 'catalog-row-BTC_USDT')).toBe(true))
    await e.get('[data-testid="danger-close"]').trigger('click')
    await openList(e, 'BTC_USDT')
    expect(value(e, 'field-risk-maker_fee_bps')).toBe('')
    expect(e.findAll('[data-testid^="tab-badge-"]')).toHaveLength(0)
    expect(has(e, 'risk-tab-summary')).toBe(false)
    expect(submit(e).attributes('disabled')).toBeDefined()
    // 动过表单：空项开始计数（还差 taker 与强平费两项）
    await input(e, 'field-risk-maker_fee_bps').setValue('2')
    expect(q(e, 'tab-badge-fees').text()).toBe('2')
    expect(has(e, 'risk-tab-summary')).toBe(true)
    expect(submit(e).attributes('disabled')).toBeDefined()
  })

  it('修改模式：「修改可交易参数」按钮旁有可见的说明，未提交的资金费修改会被丢弃', async () => {
    const { wrapper: w, i18n } = await open()
    await openEdit(w)
    expect(q(w, 'risk-open-update-hint').text()).toContain('将被丢弃')
    i18n.global.locale.value = 'en'
    await flushPromises()
    expect(q(w, 'risk-open-update-hint').text()).toContain('discarded')
    i18n.global.locale.value = 'zh-CN'
  })

  it('英文界面：页签名、徽标读屏文字与提示都有英文', async () => {
    const { wrapper: w, i18n } = await open()
    i18n.global.locale.value = 'en'
    await openList(w)
    expect(w.findAll('[role="tab"]').map((t) => t.text())).toEqual(['Basic & tradable', 'Fees', 'Risk controls', 'Funding'])
    await input(w, 'field-risk-taker_fee_bps').setValue('1001')
    expect(tab(w, 'fees').text()).toContain('1 to fix')
    expect(q(w, 'risk-tab-summary').text()).toContain('Submit is disabled')
    i18n.global.locale.value = 'zh-CN'
  })

  it('永续显示资金费页；交割（FUTURE）没有资金费页', async () => {
    const { wrapper: w } = await open()
    await openList(w)
    expect(w.findAll('[role="tab"]')).toHaveLength(4)
    expect(has(w, 'risk-funding-title')).toBe(true)
    await w.get('[data-testid="danger-close"]').trigger('click').catch(() => undefined)
    w.unmount()
    // 登记一个交割合约再上币
    const { wrapper: f } = await open()
    await q(f, 'open-registerInstrument').trigger('click')
    await flushPromises()
    const sel = f.find('[data-testid="field-inst-matcher_instance"] select')
    if (sel.exists()) await sel.setValue('1')
    else await input(f, 'field-inst-matcher_instance').setValue('1')
    await input(f, 'field-inst-symbol').setValue('FUT_USDT')
    await f.get('[data-testid="field-inst-product"] select').setValue('FUTURE')
    await f.get('[data-testid="field-inst-base_asset"] select').setValue('BTC')
    await f.get('[data-testid="field-inst-quote_asset"] select').setValue('USDT')
    await f.get('[data-testid="field-inst-settle_asset"] select').setValue('USDT')
    for (const [k, v] of [['price_scale', '2'], ['qty_scale', '3'], ['tick_size', '0.01'], ['step_size', '0.001'], ['min_qty', '0.001'], ['max_qty_limit', '1000'], ['max_qty_market', '100']] as const) {
      await input(f, `field-inst-${k}`).setValue(v)
    }
    await fillCommon(f, 'FUT_USDT')
    await submit(f).trigger('click')
    await flushPromises()
    await f.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(() => expect(has(f, 'open-list-FUT_USDT')).toBe(true))
    await openList(f, 'FUT_USDT')
    expect(f.findAll('[role="tab"]').map((t) => t.text())).toEqual(['基本与可交易参数', '费率', '风控'])
    expect(f.findAll('[role="tabpanel"]')).toHaveLength(3)
    expect(has(f, 'field-risk-funding-interval_ms')).toBe(false)
  })
})

describe('修改模式：入口与权限', () => {
  it('instrument-admin 在已上币的永续行有「修改风险参数」；已登记、下币中、已摘牌行没有；没有 instrument.update 的角色没有', async () => {
    const { wrapper: w } = await open()
    expect(has(w, 'open-risk-edit-BTC_USDT')).toBe(true)
    expect(q(w, 'open-risk-edit-BTC_USDT').text()).toBe('修改风险参数')
    expect(q(w, 'open-risk-edit-BTC_USDT').attributes('disabled')).toBeUndefined()
    for (const s of ['REG_USDT', 'OLD_USDT', 'LINK_USDT']) expect(has(w, `open-risk-edit-${s}`), s).toBe(false)
    const ro = await open('mock:account-admin')
    expect(has(ro.wrapper, 'open-risk-edit-BTC_USDT')).toBe(false)
  })
})

describe('修改模式：四页签', () => {
  it('默认落在资金费页；基本页只读并带「修改可交易参数」入口；费率与风控两页置灰并说明；资金费页可改，已有资金费时间隔只读', async () => {
    const { wrapper: w } = await open()
    await openEdit(w)
    expect(tab(w, 'funding').attributes('aria-selected')).toBe('true')
    expect(q(w, 'risk-edit-symbol').text()).toBe('BTC_USDT')
    expect(q(w, 'risk-edit-revision').text()).toBe('1')
    // 基本页：只读（没有输入框），有入口
    expect(q(w, 'tab-panel-basic').findAll('input')).toHaveLength(0)
    expect(has(w, 'risk-source')).toBe(false)
    expect(q(w, 'risk-basic-tick').text()).not.toBe('—')
    expect(q(w, 'risk-open-update').attributes('disabled')).toBeUndefined()
    // 费率、风控：当前值在，但置灰，并说明这一轮只读
    expect(q(w, 'risk-readonly-fees').text()).toContain('只读')
    expect(q(w, 'risk-readonly-risk').text()).toContain('只读')
    for (const id of ['field-risk-maker_fee_bps', 'field-risk-taker_fee_bps', 'field-risk-liquidation_fee_bps', 'field-risk-protection_band_bps', 'field-risk-limit_band_bps', 'field-risk-max_open_orders', 'field-risk-max_order_notional', 'field-risk-b0-max_notional', 'field-risk-b1-im_bps']) {
      expect(disabled(w, id), id).toBe(true)
    }
    expect(value(w, 'field-risk-maker_fee_bps')).toBe('2')
    expect(value(w, 'field-risk-b0-max_notional')).toBe('500000')
    expect(q(w, 'risk-bracket-add').attributes('disabled')).toBeDefined()
    expect(q(w, 'risk-bracket-remove-0').attributes('disabled')).toBeDefined()
    // 资金费：间隔只读（已有资金费），其余可改
    expect(value(w, 'field-risk-funding-interval_ms')).toBe('28800000')
    expect(disabled(w, 'field-risk-funding-interval_ms')).toBe(true)
    expect(has(w, 'risk-edit-interval-fixed')).toBe(true)
    for (const k of ['interest', 'clamp_band', 'impact_margin_notional']) expect(disabled(w, `field-risk-funding-${k}`), k).toBe(false)
    // 什么都没改：差异预览逐项未变、提交禁用并说明
    await fillCommon(w, 'BTC_USDT')
    expect(w.findAll('[data-testid^="risk-diff-"][data-changed="true"]')).toHaveLength(0)
    expect(has(w, 'risk-edit-no-change')).toBe(true)
    expect(submit(w).attributes('disabled')).toBeDefined()
  })

  it('差异预览「当前值 → 新值」与请求体：只发 ref、reason、base_revision、funding 四项（金额换成最小单位）；成功后目录重读、修订加一、显示待采用', async () => {
    const { wrapper: w } = await open()
    await openEdit(w)
    await input(w, 'field-risk-funding-interest').setValue('20000')
    await input(w, 'field-risk-funding-impact_margin_notional').setValue('150.5')
    await fillCommon(w, 'BTC_USDT')
    const interest = q(w, 'risk-diff-interest')
    expect(interest.attributes('data-changed')).toBe('true')
    expect(interest.find('[data-col="from"]').text()).toBe('10000')
    expect(interest.find('[data-col="to"]').text()).toBe('20000')
    expect(q(w, 'risk-diff-impact_margin_notional').find('[data-col="from"]').text()).toBe('125')
    expect(q(w, 'risk-diff-impact_margin_notional').find('[data-col="to"]').text()).toBe('150.5')
    expect(q(w, 'risk-diff-interval_ms').attributes('data-changed')).toBe('false')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('/api/pri/v1/admin/instruments/BTC_USDT/risk')
    const req = request(w)
    expect(req).toContain('"base_revision": "1"')
    expect(req).toContain('"interval_ms": 28800000')
    expect(req).toContain('"interest": 20000')
    expect(req).toContain('"clamp_band": 50000')
    expect(req).toContain('"impact_margin_notional": "15050000"')
    for (const other of ['maker_fee_bps', 'brackets', 'changes', 'risk"']) expect(req, other).not.toContain(other)
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    expect(q(w, 'catalog-update-pending').text()).toContain('待采用')
    expect(q(w, 'catalog-update-pending').text()).toContain('推送状态')
    await w.get('[data-testid="danger-close"]').trigger('click')
    // 目录重读：行详情是新值，再打开修改对话框时当前值是新值、修订号是 2
    await vi.waitFor(async () => {
      await q(w, 'catalog-risk-toggle-BTC_USDT').trigger('click')
      expect(q(w, 'catalog-risk-view-BTC_USDT-funding-interest').text()).toBe('20000')
    })
    await openEdit(w)
    expect(q(w, 'risk-edit-revision').text()).toBe('2')
    expect(q(w, 'risk-diff-interest').find('[data-col="from"]').text()).toBe('20000')
    expect(q(w, 'risk-diff-impact_margin_notional').find('[data-col="from"]').text()).toBe('150.5')
  })

  it('取值不合规：资金费页字段报错、页签徽标计数、提交禁用（规则同上市）', async () => {
    const { wrapper: w } = await open()
    await openEdit(w)
    await fillCommon(w, 'BTC_USDT')
    await input(w, 'field-risk-funding-interest').setValue('1000001')
    await input(w, 'field-risk-funding-clamp_band').setValue('0')
    expect(q(w, 'field-risk-funding-interest').text()).toContain('-1000000 到 1000000')
    expect(q(w, 'tab-badge-funding').text()).toBe('2')
    expect(has(w, 'tab-badge-fees')).toBe(false)
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-risk-funding-interest').setValue('10001')
    await input(w, 'field-risk-funding-clamp_band').setValue('50000')
    expect(has(w, 'tab-badge-funding')).toBe(false)
    expect(submit(w).attributes('disabled')).toBeUndefined()
  })

  it('先于资金费规则上市的永续（目录里没有资金费）：说明还没有规则，预填取自同类永续并写明来源，间隔可填，当前值写「未设置」；成功后有了资金费', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-no-funding')
    await openEdit(w, 'ETH_USDT')
    expect(has(w, 'risk-edit-no-funding')).toBe(true)
    expect(has(w, 'risk-edit-interval-fixed')).toBe(false)
    expect(q(w, 'risk-edit-borrowed').text()).toContain('BTC_USDT')
    expect(disabled(w, 'field-risk-funding-interval_ms')).toBe(false)
    expect(value(w, 'field-risk-funding-interval_ms')).toBe('28800000')
    expect(q(w, 'risk-diff-interval_ms').find('[data-col="from"]').text()).toBe('（未设置）')
    expect(q(w, 'risk-diff-interval_ms').attributes('data-changed')).toBe('true')
    await input(w, 'field-risk-funding-interval_ms').setValue('14400000')
    await fillCommon(w, 'ETH_USDT')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    expect(request(w)).toContain('"interval_ms": 14400000')
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    await w.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(async () => {
      await q(w, 'catalog-risk-toggle-ETH_USDT').trigger('click')
      expect(q(w, 'catalog-risk-view-ETH_USDT-funding-interval_ms').text()).toBe('14400000')
    })
  })

  it('「修改可交易参数」入口：切到现有的「修改参数」对话框（两个提交各自独立，不合并）', async () => {
    const { wrapper: w } = await open()
    await openEdit(w, 'BNB_USDT')
    expect(q(w, 'risk-edit-basic-note').text()).toContain('原子操作')
    await q(w, 'risk-open-update').trigger('click')
    await flushPromises()
    expect(has(w, 'update-high-risk')).toBe(true)
    expect(q(w, 'update-symbol').text()).toBe('BNB_USDT')
    expect(has(w, 'risk-tabs')).toBe(false)
  })
})

describe('修改模式：拒绝词与错误', () => {
  const baseApi = () => createMockApi(() => ADMIN)
  const refusing = (reason: string): AdminApi => ({ ...baseApi(), updateInstrumentRisk: async () => Promise.reject(err(409, 6006, `refused: ${reason}`, { data: [{ name: 'reason', value: reason }] })) })
  async function submitChange(w: W) {
    await openEdit(w)
    await input(w, 'field-risk-funding-interest').setValue('20000')
    await fillCommon(w, 'BTC_USDT')
    await submit(w).trigger('click')
    await flushPromises()
  }

  it('revision_conflict（真实 mock 状态机）：别人先改了，本次基于旧修订，显示中文文案与「重新读取」提示，目录不变', async () => {
    const api = baseApi()
    const { wrapper: w } = await open(ADMIN, undefined, api)
    await openEdit(w)
    await input(w, 'field-risk-funding-interest').setValue('20000')
    await fillCommon(w, 'BTC_USDT')
    // 在对话框开着时，另一位操作员已先改过（修订 1 → 2）
    await api.updateInstrumentRisk('BTC_USDT', { ref: 'x', reason: 'y', base_revision: '1', funding: { interval_ms: 28800000, interest: 30000, clamp_band: 50000, impact_margin_notional: '12500000' } }, { idempotencyKey: 'other-operator' })
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-refused-revision_conflict').text()).toContain('修订号已经变了')
    expect(has(w, 'catalog-refused-hint-revision_conflict')).toBe(true)
    expect(has(w, 'catalog-published')).toBe(false)
  })

  it('其余拒绝词（funding_interval_fixed、no_risk_section、not_updatable、invalid_request、symbol_not_found、no_change）：都显示专门文案，不是裸词也不是兜底', async () => {
    for (const r of ['funding_interval_fixed', 'no_risk_section', 'not_updatable', 'invalid_request', 'symbol_not_found', 'no_change']) {
      const { wrapper: w } = await open(ADMIN, undefined, refusing(r))
      await submitChange(w)
      const text = q(w, `catalog-refused-${r}`).text()
      expect(text, r).toContain(r)
      expect(text, r).not.toContain('目录给出的原因')
      w.unmount()
      document.body.innerHTML = ''
    }
  })

  it('9001 catalog_unknown 仍按「结果未知」处理，同键重试收口（与别的目录写一致）', () => {
    const e = new ApiError({ status: 503, errCode: 9001, errMsg: 'unknown', retry: 'RETRY_BACKOFF', retryAfterMs: '1000', requestId: 'r', reason: 'catalog_unknown' })
    const info = mapError(e, { operationId: 'updateInstrumentRisk' })
    expect(info.kind).toBe('catalog_unknown')
    expect(info.effect).toBe('unknown')
    expect(info.advice.replaySameKey).toBe(true)
  })

  it('6006 的目录拒绝按目录拒绝处理，原因词在 closeData.reason；422 是通用的参数无效，不是目录拒绝', () => {
    const refused = new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: 'funding_interval_fixed' }] })
    const info = mapError(refused, { operationId: 'updateInstrumentRisk' })
    expect(info.kind).toBe('catalog_refused')
    expect(info.closeData?.['reason']).toBe('funding_interval_fixed')
    const bad = new ApiError({ status: 422, errCode: 1001, errMsg: 'funding is out of range', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x' })
    expect(mapError(bad, { operationId: 'updateInstrumentRisk' }).kind).not.toBe('catalog_refused')
  })

  it('两种语言的文案：新增的修改资金费词（funding_interval_fixed、no_risk_section）与其余词在中文和英文里都有专门文案', () => {
    const refused = (reason: string) => mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: reason }] }), { operationId: 'updateInstrumentRisk' })
    const render = (locale: 'zh-CN' | 'en', r: string) => mount(CatalogResult, { props: { info: refused(r) }, global: { plugins: [createI18n({ legacy: false, locale, messages: { 'zh-CN': zhCN, en } })] } }).text()
    for (const r of ['revision_conflict', 'not_updatable', 'invalid_request', 'funding_interval_fixed', 'no_change', 'no_risk_section', 'symbol_not_found']) {
      expect(render('zh-CN', r), r).not.toContain('目录给出的原因')
      expect(render('en', r), r).not.toContain('Reason given by the catalog')
    }
    expect(render('zh-CN', 'funding_interval_fixed')).toContain('间隔')
    expect(render('en', 'funding_interval_fixed')).toContain('interval')
  })
})

describe('mock 目录：updateInstrumentRisk 与后端同一套规则', () => {
  const api = () => createMockApi(() => ADMIN)
  const fund = { interval_ms: 28800000, interest: 10001, clamp_band: 50000, impact_margin_notional: '12500000' }
  let n = 0
  const call = (a: AdminApi, symbol: string, rev: string, funding = fund, k = `k${(n += 1)}`) => a.updateInstrumentRisk(symbol, { ref: 'r', reason: 'y', base_revision: rev, funding }, { idempotencyKey: k })
  const reason = async (p: Promise<unknown>) => ((await p.catch((e: unknown) => e)) as ApiError).data

  it('成功：新 release、修订加一；拒绝词与后端 Reason* 一致；越界是 422/1001', async () => {
    const a = api()
    expect(await call(a, 'BTC_USDT', '1')).toMatchObject({ applied: true, result: 'applied', published: true })
    expect((await a.getInstrumentCatalog()).items?.find((i) => (i as { symbol: string }).symbol === 'BTC_USDT')).toMatchObject({ revision: '2' })
    expect(await reason(call(a, 'BTC_USDT', '1'))).toEqual([{ name: 'reason', value: 'revision_conflict' }])
    expect(await reason(call(a, 'BTC_USDT', '2', fund, 'again'))).toEqual([{ name: 'reason', value: 'no_change' }])
    expect(await reason(call(a, 'BTC_USDT', '2', { ...fund, interval_ms: 14400000 }))).toEqual([{ name: 'reason', value: 'funding_interval_fixed' }])
    expect(await reason(call(a, 'REG_USDT', '1'))).toEqual([{ name: 'reason', value: 'not_updatable' }])
    expect(await reason(call(a, 'NOPE_USDT', '1'))).toEqual([{ name: 'reason', value: 'symbol_not_found' }])
    expect(((await call(a, 'ETH_USDT', '1', { ...fund, interest: 1000001 }).catch((e: unknown) => e)) as ApiError).status).toBe(422)
    // 取值校验在合约查找之前：越界的值打在不存在的合约上也是 422
    expect(((await call(a, 'NOPE_USDT', '1', { ...fund, interest: 1000001 }).catch((e: unknown) => e)) as ApiError).status).toBe(422)
  })

  it('交割合约带资金费：合约存在时 422，即使修订过期、合约还只是已登记（早于 revision_conflict 与 not_updatable）', async () => {
    const a = createMockApi(() => ADMIN)
    await a.registerInstrument({ ref: 'r', reason: 'y', instrument: { matcher_instance: 1, symbol: 'FUT_USDT', product: 'FUTURE', payoff: 'LINEAR', base_asset: 'BTC', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: 2, qty_scale: 3, qty_unit: 'BASE_ASSET', tick_size: '0.01', step_size: '0.001', min_qty: '0.001', max_qty_limit: '1000', max_qty_market: '100' } }, { idempotencyKey: 'reg-fut' })
    const e = (await call(a, 'FUT_USDT', '99').catch((x: unknown) => x)) as ApiError
    expect(e.status).toBe(422)
    expect(e.errCode).toBe(1001)
  })

  it('没有存风险参数的已上币合约：旧修订先得 revision_conflict（修订检查在 no_risk_section 之前），修订对了才是 no_risk_section', async () => {
    history.replaceState({}, '', '/?scenario=catalog-no-risk')
    const a = createMockApi(() => ADMIN)
    expect(await reason(call(a, 'ETH_USDT', '9'))).toEqual([{ name: 'reason', value: 'revision_conflict' }])
    expect(await reason(call(a, 'ETH_USDT', '1'))).toEqual([{ name: 'reason', value: 'no_risk_section' }])
  })

  it('没有 instrument.update 权限 403；同键重放 replayed、同键异体 6002', async () => {
    const ro = createMockApi(() => 'mock:account-admin')
    expect(((await call(ro, 'BTC_USDT', '1').catch((e: unknown) => e)) as ApiError).status).toBe(403)
    const a = api()
    await call(a, 'BTC_USDT', '1', fund, 'same')
    expect(await call(a, 'BTC_USDT', '1', fund, 'same')).toMatchObject({ replayed: true })
    expect(((await call(a, 'BTC_USDT', '1', { ...fund, interest: 10002 }, 'same').catch((e: unknown) => e)) as ApiError).errCode).toBe(6002)
  })
})
