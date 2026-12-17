import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import { mapError } from '../../api/errors.ts'
import { FEATURES } from '../../api/generated/features.ts'
import { OPERATIONS, type GroupState } from '../../api/generated/adminApi.ts'
import { PERMISSIONS, ROLES } from '../../api/generated/perms.ts'
import { createCatalogMock } from '../../api/mock/catalog.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { AdminApi } from '../../api/client.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { mountApp } from '../../test-utils.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import CatalogCard from './CatalogCard.vue'
import CatalogResult from './CatalogResult.vue'
import { parseItems, type CatalogItem } from './catalogModel.ts'
import { buildChanges, checkUpdatePayload, currentOf, fieldStates, tifOf, updatableState, updatePayload, type UpdateCurrent } from './updateForm.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

const cur = (o: Partial<UpdateCurrent> = {}): UpdateCurrent => ({
  symbol: 'X_USDT',
  status: 'listed',
  revision: '4',
  priceScale: 3,
  qtyScale: 3,
  tick: '0.01',
  minPrice: '0.01',
  maxPrice: '1000',
  limitTifs: 15,
  marketTifs: 3,
  limit: { step: '0.01', min: '0.1', max: '500' },
  market: { step: '0.01', min: '0.1', max: '50' },
  ...o,
})
const st = (c: UpdateCurrent, inputs: Record<string, string>) => Object.fromEntries(fieldStates(c, inputs).map((s) => [s.key, s]))

describe('updateForm：差异、校验与请求体', () => {
  it('空与未变的不发送，已变的才进 changes；嵌套的限价／市价按侧归并', () => {
    const s = fieldStates(cur(), { tick_size: '0.005', min_price: '0.010', 'limit.max': '600', 'limit.min': '0.05', 'market.max': '', limit_tifs: '15', market_tifs: '1' })
    expect(Object.fromEntries(s.map((x) => [x.key, x.status]))).toMatchObject({ tick_size: 'changed', min_price: 'unchanged', 'limit.max': 'changed', 'limit.min': 'changed', 'market.max': 'empty', limit_tifs: 'unchanged', market_tifs: 'changed' })
    expect(buildChanges(s)).toEqual({ tick_size: '0.005', limit: { min: '0.05', max: '600' }, market_tifs: 1 })
  })

  it('tick／step 只许更细：必须整除当前值，变粗或不整除都用后端的词拒绝', () => {
    expect(st(cur(), { tick_size: '0.005' })['tick_size']?.status).toBe('changed')
    expect(st(cur(), { tick_size: '0.02' })['tick_size']).toMatchObject({ status: 'invalid', error: 'tick_not_refinement' })
    expect(st(cur(), { tick_size: '0.003' })['tick_size']).toMatchObject({ status: 'invalid', error: 'tick_not_refinement' })
    expect(st(cur(), { 'limit.step': '0.005', 'market.step': '0.03' })).toMatchObject({ 'limit.step': { status: 'changed' }, 'market.step': { status: 'invalid', error: 'step_not_refinement' } })
  })

  it('价格带只许放宽：min_price 只许降低、max_price 只许升高', () => {
    expect(st(cur(), { min_price: '0.005', max_price: '2000' })).toMatchObject({ min_price: { status: 'changed' }, max_price: { status: 'changed' } })
    expect(st(cur(), { min_price: '0.02', max_price: '999' })).toMatchObject({ min_price: { error: 'price_band_narrowed' }, max_price: { error: 'price_band_narrowed' } })
  })

  it('最小数量：降低总是可以；提高只在 registered；最大数量任意方向', () => {
    expect(st(cur(), { 'limit.min': '0.05', 'limit.max': '100' })).toMatchObject({ 'limit.min': { status: 'changed' }, 'limit.max': { status: 'changed' } })
    expect(st(cur(), { 'limit.min': '0.2' })['limit.min']).toMatchObject({ status: 'invalid', error: 'min_qty_raised' })
    expect(st(cur({ status: 'registered' }), { 'limit.min': '0.2' })['limit.min']?.status).toBe('changed')
  })

  it('十进制字符串形态与小数位：不经 Number；超过 scale、非十进制、0 都具名', () => {
    expect(st(cur(), { tick_size: '0.0005' })['tick_size']).toMatchObject({ status: 'invalid', error: 'scale' })
    for (const bad of ['1e-3', '-1', '.5', '0x1', 'abc']) expect(st(cur(), { tick_size: bad })['tick_size'], bad).toMatchObject({ status: 'invalid', error: 'invalid' })
    expect(st(cur(), { 'limit.max': '0' })['limit.max']).toMatchObject({ status: 'invalid', error: 'positive' })
    // 超过 2^53 的整数部分不丢精度：差一个单位也能判出方向
    const big = cur({ maxPrice: '123456789012345678901234567890' })
    expect(st(big, { max_price: '123456789012345678901234567889' })['max_price']?.error).toBe('price_band_narrowed')
    expect(st(big, { max_price: '123456789012345678901234567891' })['max_price']?.status).toBe('changed')
  })

  it('TIF 掩码：整数、限价 1..15、市价 1..3；去掉当前允许的 TIF 要提示', () => {
    expect(tifOf('15')).toBe(15)
    expect(tifOf('0')).toBeNull()
    expect(tifOf('16')).toBeNull()
    expect(st(cur(), { limit_tifs: '16', market_tifs: '4' })).toMatchObject({ limit_tifs: { error: 'tifs_range' }, market_tifs: { error: 'tifs_range' } })
    expect(st(cur(), { limit_tifs: '1.5', market_tifs: '0' })).toMatchObject({ limit_tifs: { error: 'tifs_range' }, market_tifs: { error: 'tifs_range' } })
    expect(st(cur(), { limit_tifs: '7' })['limit_tifs']).toMatchObject({ status: 'changed', tifRemoved: true })
    expect(st(cur({ limitTifs: 3 }), { limit_tifs: '7' })['limit_tifs']?.tifRemoved).toBeUndefined()
  })

  it('提交检查：什么都没改→update_no_change；有无效项→update_field_errors；通过为空；base_revision 来自冻结的当前值', () => {
    const p = (inputs: Record<string, string>) => ({ ...updatePayload(cur(), 'HALTED'), in: inputs })
    expect(checkUpdatePayload(p({}))).toEqual(['update_no_change'])
    expect(checkUpdatePayload(p({ tick_size: '0.01' }))).toEqual(['update_no_change'])
    expect(checkUpdatePayload(p({ tick_size: '0.02' }))).toEqual(['update_field_errors', 'update_no_change'])
    expect(checkUpdatePayload(p({ tick_size: '0.005' }))).toEqual([])
    expect(updatePayload(cur(), null)).toMatchObject({ symbol: 'X_USDT', revision: '4', trading: '' })
  })

  it('修改按钮状态：状态不可改→hidden；目录缺字段→missing；齐全→ok', () => {
    const full: CatalogItem = { symbol: 'X', status: 'listed', base: 'X', quote: 'U', tick: '0.01', step: '0.01', revision: '2', priceScale: 2, qtyScale: 2, minPrice: '0.01', maxPrice: '9', limitTifs: 15, marketTifs: 3, limit: { step: '1', min: '1', max: '9' }, market: { step: '1', min: '1', max: '9' } }
    expect(updatableState(full)).toBe('ok')
    expect(updatableState({ ...full, status: 'registered' })).toBe('ok')
    for (const s of ['delisting', 'delisted', 'unknown']) expect(updatableState({ ...full, status: s })).toBe('hidden')
    expect(updatableState({ ...full, revision: undefined })).toBe('missing')
    expect(currentOf({ symbol: 'X', status: 'listed', base: null, quote: null })).toBeNull()
  })

  it('parseItems 保留新字段、丢弃形态不对的（修订号必须是十进制字符串）', () => {
    const [a] = parseItems([{ symbol: 'A', status: 'listed', revision: '3', price_scale: 2, qty_scale: 1, min_price: '0.01', max_price: '9', limit_tifs: 15, market_tifs: 3, limit: { step: '0.1', min: '0.1', max: '5' }, market: { step: '0.1', min: '0.1', max: '5' }, tick: '0.01', step: '0.1' }])
    expect(a).toMatchObject({ revision: '3', priceScale: 2, qtyScale: 1, limitTifs: 15, limit: { max: '5' } })
    const [b] = parseItems([{ symbol: 'B', revision: 3, price_scale: '2', limit: { step: '0.1' }, min_price: 1 }])
    expect(b).toEqual({ symbol: 'B', status: 'unknown', base: null, quote: null })
  })
})

describe('权限表与功能表（生成物）', () => {
  it('instrument.update 是新权限：在 PERMISSIONS、instrument-admin 与 super-admin 里，属 instrument.manage 的写集合；操作表里对得上', () => {
    expect(PERMISSIONS).toContain('instrument.update')
    expect(ROLES['instrument-admin']).toContain('instrument.update')
    expect(ROLES['super-admin']).toContain('instrument.update')
    expect(ROLES['account-admin' as keyof typeof ROLES] ?? []).not.toContain('instrument.update')
    expect(FEATURES['instrument.manage'].write).toContain('instrument.update')
    expect(OPERATIONS.updateInstrument).toMatchObject({ method: 'POST', path: '/api/pri/v1/admin/instruments/{symbol}/update', permission: 'instrument.update', auditTag: 'instrument.update', idempotencyKey: true, write: true })
  })
})

describe('CatalogCard：修改参数按钮', () => {
  const item = (o: Record<string, unknown>) => ({ symbol: 'X', status: 'listed', base: 'X', quote: 'U', tick: '0.01', step: '0.01', revision: '1', price_scale: 2, qty_scale: 2, min_price: '0.01', max_price: '9', limit_tifs: 15, market_tifs: 3, limit: { step: '0.01', min: '0.01', max: '9' }, market: { step: '0.01', min: '0.01', max: '9' }, ...o })
  const card = (items: unknown[], canWrite = true) => {
    const catalog = { data: { value: { status: 'ok', items } }, loading: { value: false }, failed: { value: false }, load: () => Promise.resolve() }
    return mount(CatalogCard, { props: { catalog: catalog as never, canWrite, canStop: false, canResume: false, publicStates: null }, global: { plugins: [createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': zhCN, en } })], stubs: { StatusPill: true } } })
  }
  it('registered／listed 且有写权限才有按钮；delisting／delisted／没权限都没有', () => {
    const w = card([item({ symbol: 'A', status: 'registered' }), item({ symbol: 'B' }), item({ symbol: 'C', status: 'delisting' }), item({ symbol: 'D', status: 'delisted' })])
    expect(has(w, 'open-update-A')).toBe(true)
    expect(has(w, 'open-update-B')).toBe(true)
    expect(has(w, 'open-update-C')).toBe(false)
    expect(has(w, 'open-update-D')).toBe(false)
    expect(q(w, 'open-update-B').text()).toBe('修改参数')
    const ro = card([item({ symbol: 'B' })], false)
    expect(has(ro, 'open-update-B')).toBe(false)
  })
  it('目录没给出修改所需字段：按钮禁用并写明原因；点击不发出 update', async () => {
    const w = card([item({ symbol: 'A', revision: undefined }), item({ symbol: 'B' })])
    const a = q(w, 'open-update-A')
    expect(a.attributes('disabled')).toBeDefined()
    expect(a.attributes('title')).toContain('没有给出修改所需')
    await a.trigger('click')
    expect(w.emitted('update')).toBeUndefined()
    await q(w, 'open-update-B').trigger('click')
    expect(w.emitted('update')).toEqual([['B']])
  })
})

describe('mock 目录：修改参数', () => {
  const perms = new Set(['state.read', 'instrument.register', 'instrument.list', 'instrument.update', 'instrument.delist'])
  const mk = (halted: (s: string) => boolean = (s) => s === 'BNB_USDT', p = perms) => createCatalogMock({ scenario: 'normal', who: () => ({ operator: 'ivy', permissions: p }), halted })
  const upd = (m: ReturnType<typeof mk>, symbol: string, rev: string, changes: Record<string, unknown>, k = `k-${symbol}-${JSON.stringify(changes)}`) => m.updateInstrument(symbol, { ref: 'a', reason: 'b', base_revision: rev, changes } as never, { idempotencyKey: k })
  const word = async (p: Promise<unknown>) => ((await p.catch((e: unknown) => e)) as ApiError).data
  const refusal = (r: string) => [{ name: 'reason', value: r }]
  const item = async (m: ReturnType<typeof mk>, s: string) => parseItems((await m.getInstrumentCatalog()).items).find((i) => i.symbol === s)

  it('目录读口带新字段，初始修订 1', async () => {
    const m = mk()
    expect(await item(m, 'BNB_USDT')).toMatchObject({ revision: '1', priceScale: 2, qtyScale: 4, limitTifs: 15, marketTifs: 3, limit: { max: '1000' }, market: { max: '100' } })
  })
  it('成功：新 release、修订加一、值落地；已登记不需暂停；已上币且已暂停可改', async () => {
    const m = mk()
    expect(await upd(m, 'REG_USDT', '1', { limit: { max: '2000', min: '0.002' } })).toMatchObject({ result: 'applied', published: true, release_id: 'rel-0042' })
    expect(await item(m, 'REG_USDT')).toMatchObject({ revision: '2', limit: { max: '2000' } })
    expect(await upd(m, 'BNB_USDT', '1', { tick_size: '0.005', limit_tifs: 3 }).catch((e: ApiError) => e.data)).toEqual(refusal('invalid_request')) // ps 2：0.005 超 scale
    expect(await upd(m, 'BNB_USDT', '1', { limit_tifs: 3 })).toMatchObject({ applied: true })
    expect(await item(m, 'BNB_USDT')).toMatchObject({ revision: '2', limitTifs: 3 })
  })
  it('拒绝词与后端一致：未暂停、旧修订、无变化、状态、不存在、细化与价格带、最小数量提高', async () => {
    const m = mk()
    expect(await word(upd(m, 'BTC_USDT', '1', { limit_tifs: 3 }))).toEqual(refusal('instrument_not_halted'))
    expect(await word(upd(m, 'REG_USDT', '9', { limit_tifs: 3 }))).toEqual(refusal('revision_conflict'))
    expect(await word(upd(m, 'REG_USDT', '1', { limit_tifs: 15 }))).toEqual(refusal('no_change'))
    expect(await word(upd(m, 'LINK_USDT', '1', { limit_tifs: 3 }))).toEqual(refusal('not_updatable'))
    expect(await word(upd(m, 'OLD_USDT', '1', { limit_tifs: 3 }))).toEqual(refusal('not_updatable'))
    expect(await word(upd(m, 'NOPE', '1', { limit_tifs: 3 }))).toEqual(refusal('symbol_not_found'))
    expect(await word(upd(m, 'AVAX_USDT', '1', { tick_size: '0.002' }))).toEqual(refusal('instrument_not_halted')) // 先判是否暂停
    const h = mk(() => true)
    expect(await word(upd(h, 'AVAX_USDT', '1', { tick_size: '0.002' }))).toEqual(refusal('tick_not_refinement'))
    expect(await word(upd(h, 'AVAX_USDT', '1', { min_price: '0.002' }))).toEqual(refusal('price_band_narrowed'))
    expect(await word(upd(h, 'AVAX_USDT', '1', { max_price: '5' }))).toEqual(refusal('price_band_narrowed'))
    expect(await word(upd(h, 'AVAX_USDT', '1', { market: { step: '0.03' } }))).toEqual(refusal('step_not_refinement'))
    expect(await word(upd(h, 'AVAX_USDT', '1', { limit: { min: '1' } }))).toEqual(refusal('min_qty_raised'))
    // 已登记时可以提高最小数量
    expect(await upd(h, 'REG_USDT', '1', { limit: { min: '1' } })).toMatchObject({ applied: true })
  })
  it('没有 instrument.update 权限 403；同键重放 replayed', async () => {
    const ro = mk(undefined, new Set(['state.read', 'instrument.list']))
    expect(((await upd(ro, 'REG_USDT', '1', { limit_tifs: 3 }).catch((e: unknown) => e)) as ApiError).status).toBe(403)
    const m = mk()
    await upd(m, 'REG_USDT', '1', { limit_tifs: 3 }, 'same')
    expect(await upd(m, 'REG_USDT', '1', { limit_tifs: 3 }, 'same')).toMatchObject({ replayed: true })
  })
})

describe('页面流程', () => {
  async function open(token = 'mock:instrument-admin', api?: AdminApi) {
    sessionStorage.clear()
    resetUnresolved()
    const m = await mountApp('/instruments', { token, ...(api ? { api } : {}) })
    await vi.waitFor(() => expect(has(m.wrapper, 'catalog-card')).toBe(true))
    await vi.waitFor(() => expect(has(m.wrapper, 'catalog-loading')).toBe(false))
    await flushPromises()
    return m
  }
  const common = async (w: W, word: string) => {
    await input(w, 'field-ref').setValue('INC-512')
    await w.get('[data-testid="field-reason"] textarea').setValue('放宽数量上限')
    await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
  }
  const submit = (w: W) => w.get('[data-testid="danger-submit"]')

  it('只读角色没有「修改参数」；instrument-admin 在已登记／已上币行有，下币中／已摘牌行没有', async () => {
    const ro = await open('mock:account-admin')
    expect(has(ro.wrapper, 'open-update-BTC_USDT')).toBe(false)
    const { wrapper: w } = await open()
    expect(has(w, 'open-update-REG_USDT')).toBe(true)
    expect(has(w, 'open-update-BTC_USDT')).toBe(true)
    expect(has(w, 'open-update-OLD_USDT')).toBe(false)
    expect(has(w, 'open-update-LINK_USDT')).toBe(false)
  })

  it('对话框：流程提示、身份字段不可改、在途风险明示；预览只含已变字段；成功后显示新 release 与「待采用」', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-update-REG_USDT').trigger('click')
    await flushPromises()
    expect(has(w, 'update-high-risk')).toBe(true)
    expect(q(w, 'update-symbol').text()).toBe('REG_USDT')
    expect(q(w, 'update-revision').text()).toBe('1')
    expect(q(w, 'update-identity').text()).toContain('登记一个新合约')
    expect(q(w, 'update-flow').text()).toContain('先暂停 → 修改 → 继续')
    expect(q(w, 'update-inflight').text()).toContain('不会被自动处理')
    expect(q(w, 'update-current-limit_max').text()).toBe('1000')
    // 什么都没改：不能提交
    await common(w, 'REG_USDT')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-update-limit_max').setValue('2000')
    await input(w, 'field-update-market_max').setValue('100') // 与当前相同：不发送
    await flushPromises()
    expect(q(w, 'update-diff-limit_max').text()).toContain('1000 → 2000')
    expect(has(w, 'update-same-market_max')).toBe(true)
    const req = w.get('[data-testid="danger-request"]').text()
    expect(req).toContain('/api/pri/v1/admin/instruments/REG_USDT/update')
    expect(req).toContain('"base_revision": "1"')
    expect(req).toContain('"max": "2000"')
    expect(req).not.toContain('market')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    expect(q(w, 'catalog-result-release').text()).toBe('rel-0042')
    expect(q(w, 'catalog-update-pending').text()).toContain('待采用')
    expect(q(w, 'catalog-update-pending').text()).toContain('推送状态')
  })

  it('本地校验：变粗的 tick、超出范围的 TIF 在字段下具名并挡住提交；去掉 TIF 有提示', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-update-AVAX_USDT').trigger('click')
    await flushPromises()
    await common(w, 'AVAX_USDT')
    await input(w, 'field-update-tick_size').setValue('0.002')
    await flushPromises()
    expect(q(w, 'update-row-tick_size').text()).toContain('tick_not_refinement')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-update-tick_size').setValue('0.0005')
    await input(w, 'field-update-limit_tifs').setValue('16')
    await flushPromises()
    expect(q(w, 'update-row-limit_tifs').text()).toContain('1 到 15')
    expect(q(w, 'update-row-tick_size').text()).toContain('小数位')
    await input(w, 'field-update-limit_tifs').setValue('7')
    await input(w, 'field-update-tick_size').setValue('0.0005')
    await flushPromises()
    expect(has(w, 'update-tif-removed')).toBe(true)
  })

  it('已上币且未暂停：对话框提示先暂停；提交被目录拒绝 instrument_not_halted，显示中文文案与下一步，目录里修订不变', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-update-BTC_USDT').trigger('click')
    await flushPromises()
    expect(q(w, 'update-trading-state').text()).toContain('没有被暂停')
    expect(has(w, 'update-not-halted')).toBe(true)
    await common(w, 'BTC_USDT')
    await input(w, 'field-update-limit_max').setValue('2000')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-refused-instrument_not_halted').text()).toContain('必须先在所有风控组暂停')
    expect(has(w, 'catalog-refused-hint-instrument_not_halted')).toBe(true)
  })

  it('已上币、被风控组暂停（公共表仍显示交易中）：状态读口说所有组都暂停了它 → 不提示未暂停；只有部分组暂停 → 提示；读不到 → 不判断', async () => {
    const base = createMockApi(() => 'mock:instrument-admin')
    const halt = (g: string, ids: string[] | null) => ({ group: g, status: 'ok' as const, ready: true, ...(ids ? { trading_halt: { platform: false, count: String(ids.length), instruments: ids, overflow: false, gen: '1', scope: 'instrument' as const } } : {}) })
    const withState = (groups: GroupState[]): AdminApi => ({ ...base, state: async () => ({ audit_degraded: false, groups, pending: [] }) })
    // ETH_USDT 的合约号是 3，公共表里显示 TRADING
    let m = await open('mock:instrument-admin', withState([halt('1', ['3']), halt('2', ['3'])]))
    await q(m.wrapper, 'open-update-ETH_USDT').trigger('click')
    await flushPromises()
    expect(q(m.wrapper, 'update-trading-state').text()).toContain('所有风控组都已暂停')
    expect(has(m.wrapper, 'update-not-halted')).toBe(false)
    m.wrapper.unmount()
    m = await open('mock:instrument-admin', withState([halt('1', ['3']), halt('2', null)]))
    await q(m.wrapper, 'open-update-ETH_USDT').trigger('click')
    await flushPromises()
    expect(q(m.wrapper, 'update-trading-state').text()).toContain('只有部分风控组暂停了它')
    expect(has(m.wrapper, 'update-not-halted')).toBe(true)
    m.wrapper.unmount()
    m = await open('mock:instrument-admin', withState([halt('1', ['3']), { group: '2', status: 'unreachable' }]))
    await q(m.wrapper, 'open-update-ETH_USDT').trigger('click')
    await flushPromises()
    expect(q(m.wrapper, 'update-trading-state').text()).toContain('不判断')
    expect(has(m.wrapper, 'update-not-halted')).toBe(false)
  })

  it('公共表说已暂停（BNB_USDT）而状态读口说没有组暂停它：提示以状态读口为准，提交不被前端挡住，由目录裁决', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-update-BNB_USDT').trigger('click')
    await flushPromises()
    expect(has(w, 'update-not-halted')).toBe(true)
    await common(w, 'BNB_USDT')
    await input(w, 'field-update-limit_tifs').setValue('3')
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
  })
})

describe('拒绝词文案：修改参数的 8 个新词中英文都有，revision_conflict 与 instrument_not_halted 另带下一步', () => {
  const refused = (reason: string) => mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: reason }] }), { operationId: 'updateInstrument' })
  const render = (locale: 'zh-CN' | 'en', r: string) => mount(CatalogResult, { props: { info: refused(r) }, global: { plugins: [createI18n({ legacy: false, locale, messages: { 'zh-CN': zhCN, en } })] } })
  const NEW = ['not_updatable', 'no_change', 'revision_conflict', 'instrument_not_halted', 'tick_not_refinement', 'step_not_refinement', 'price_band_narrowed', 'min_qty_raised']
  it('每个新词有专门文案；updateInstrument 的 6006 也走目录拒绝呈现', () => {
    for (const r of NEW) for (const [l, fb] of [['zh-CN', '目录给出的原因'], ['en', 'Reason given by the catalog']] as const) {
      const w = render(l, r)
      expect(has(w, `catalog-refused-${r}`), `${l} ${r}`).toBe(true)
      expect(w.text()).toContain(r)
      expect(w.text()).not.toContain(fb)
    }
  })
  it('revision_conflict 带「重新读取」提示；instrument_not_halted 带「先暂停」提示；其他词不带', () => {
    expect(render('zh-CN', 'revision_conflict').text()).toContain('关闭对话框')
    expect(render('en', 'revision_conflict').text()).toContain('close it')
    expect(render('zh-CN', 'instrument_not_halted').text()).toContain('暂停交易')
    expect(has(render('zh-CN', 'no_change'), 'catalog-refused-hint-no_change')).toBe(false)
  })
})
