import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import { mapError } from '../../api/errors.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import CatalogResult from './CatalogResult.vue'
import { GATE_REFUSALS, KNOWN_REFUSALS } from './catalogModel.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const ADMIN = 'mock:instrument-admin'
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

async function open(token = ADMIN, scenario?: string) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/instruments', { token })
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-card')).toBe(true))
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-loading')).toBe(false))
  await flushPromises()
  return m
}
const typeConfirm = (w: W, word: string) => w.get('[data-testid="danger-confirm-input"] input').setValue(word)
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
async function fillCommon(w: W) {
  await input(w, 'field-ref').setValue('REL-77')
  await w.get('[data-testid="field-reason"] textarea').setValue('新品种上线')
}
async function fillList(w: W, symbol: string) {
  // 目录里已有归属行的实例是下拉；目录还没有行（例如刚初始化）时是文本框
  const sel = w.find('[data-testid="field-inst-matcher_instance"] select')
  if (sel.exists()) await sel.setValue('1')
  else await input(w, 'field-inst-matcher_instance').setValue('1')
  await input(w, 'field-inst-symbol').setValue(symbol)
  await w.get('[data-testid="field-inst-base_asset"] select').setValue('BTC')
  await w.get('[data-testid="field-inst-quote_asset"] select').setValue('USDT')
  await w.get('[data-testid="field-inst-settle_asset"] select').setValue('USDT')
  await input(w, 'field-inst-price_scale').setValue('2')
  await input(w, 'field-inst-qty_scale').setValue('3')
  await input(w, 'field-inst-tick_size').setValue('0.01')
  await input(w, 'field-inst-step_size').setValue('0.001')
  await input(w, 'field-inst-min_qty').setValue('0.001')
  await input(w, 'field-inst-max_qty_limit').setValue('1000')
  await input(w, 'field-inst-max_qty_market').setValue('100')
  await fillCommon(w)
  await typeConfirm(w, symbol)
}

describe('合约目录：release 视图', () => {
  it('显示 release 编号、内容哈希前缀、发布时间与目录里的合约', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'catalog-release-id').text()).toBe('rel-0041')
    expect(q(w, 'catalog-hash').text()).toMatch(/^[0-9a-f]{16}…$/)
    expect(q(w, 'catalog-published-at').text()).not.toBe('—')
    expect(has(w, 'catalog-row-BTC_USDT')).toBe(true)
    expect(q(w, 'catalog-public-BTC_USDT').text()).toContain('已在表中')
    // 目录状态具名：已上币／已登记／已摘牌
    expect(q(w, 'catalog-row-BTC_USDT').text()).toContain('已上币')
    expect(q(w, 'catalog-row-REG_USDT').text()).toContain('已登记')
    expect(q(w, 'catalog-row-LINK_USDT').text()).toContain('已摘牌')
  })

  it('各状态具名降级；截断有提示', async () => {
    const names: [string, string, string][] = [
      ['catalog-not-supported', 'not_supported', '目录服务暂不支持（未接入）'],
      ['catalog-not-configured', 'not_configured', '合约目录未配置'],
      ['catalog-unavailable', 'unavailable', 'warming_up'],
      ['catalog-unauthorized', 'unauthorized', '拒绝了读凭据'],
      ['catalog-unknown', 'unknown', '没有给出可用回答'],
    ]
    for (const [sc, id, text] of names) {
      const { wrapper: w } = await open(ADMIN, sc)
      expect(q(w, `catalog-${id}`).text(), sc).toContain(text)
      expect(has(w, 'catalog-table')).toBe(false)
      expect(has(w, 'catalog-write-unsupported-hint'), sc).toBe(sc === 'catalog-not-supported' || sc === 'catalog-not-configured')
      if (id === 'not_supported') expect(q(w, 'catalog-write-unsupported-hint').text()).toContain('提交会得到「暂不支持」')
      expect(has(w, 'open-registerInstrument'), sc).toBe(true)
    }
    const { wrapper: t } = await open(ADMIN, 'catalog-truncated')
    expect(q(t, 'catalog-truncated').text()).toContain('5')
  })
})

describe('权限', () => {
  it('account-admin 与只读角色看得到 release 视图，但没有登记／上币／下币按钮', async () => {
    for (const token of ['mock:account-admin', 'mock:resumer']) {
      const { wrapper: w } = await open(token)
      expect(has(w, 'catalog-card')).toBe(true)
      expect(has(w, 'open-registerInstrument')).toBe(false)
      expect(has(w, 'open-delist-BTC_USDT')).toBe(false)
      expect(has(w, 'open-list-REG_USDT')).toBe(false)
      expect(has(w, 'open-halt-BTC_USDT')).toBe(false)
    }
  })

  it('行操作按状态：已登记只有「上币」；已上币有「下币」且没有「上币」；已摘牌没有按钮', async () => {
    const { wrapper: w } = await open()
    expect(has(w, 'open-list-REG_USDT')).toBe(true)
    expect(has(w, 'open-delist-REG_USDT')).toBe(false)
    expect(has(w, 'open-list-BTC_USDT')).toBe(false)
    expect(has(w, 'open-delist-BTC_USDT')).toBe(true)
    expect(has(w, 'open-list-LINK_USDT')).toBe(false)
    expect(has(w, 'open-delist-LINK_USDT')).toBe(false)
  })

  it('行操作按状态：下币中的行只有「完成摘牌」（第二步），没有「下币」「上币」；已摘牌没有', async () => {
    const { wrapper: w } = await open()
    expect(has(w, 'open-delist-done-OLD_USDT')).toBe(true)
    expect(has(w, 'open-delist-OLD_USDT')).toBe(false)
    expect(has(w, 'open-list-OLD_USDT')).toBe(false)
    expect(has(w, 'open-delist-done-BTC_USDT')).toBe(false)
    expect(has(w, 'open-delist-done-LINK_USDT')).toBe(false)
    expect(q(w, 'open-delist-done-OLD_USDT').text()).toBe('完成摘牌')
  })

  it('没有 instrument 写档的角色看不到「完成摘牌」', async () => {
    const { wrapper: w } = await open('mock:account-admin')
    expect(has(w, 'open-delist-done-OLD_USDT')).toBe(false)
  })
})

describe('登记合约', () => {
  it('表单校验：小数位超过 scale、scale 非 0..18 整数、symbol 含空白都挡住提交；通过后发布，目录里出现「已登记」，没有「下币」按钮，不显示采用事实', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-registerInstrument').trigger('click')
    await flushPromises()
    expect(has(w, 'register-high-risk')).toBe(true)
    await fillList(w, 'NEW_USDT')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await input(w, 'field-inst-tick_size').setValue('0.001') // price_scale 2，3 位小数
    expect(submit(w).attributes('disabled')).toBeDefined()
    expect(w.text()).toContain('最小价格变动的小数位超出')
    await input(w, 'field-inst-tick_size').setValue('0.01')
    await input(w, 'field-inst-price_scale').setValue('19')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-inst-price_scale').setValue('2')
    await input(w, 'field-inst-symbol').setValue('NEW USDT')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-inst-symbol').setValue('NEW_USDT')
    await typeConfirm(w, 'NEW_USDT')
    const body = w.get('[data-testid="danger-request"] pre').text()
    expect(body).toContain('"tick_size": "0.01"')
    expect(body).toContain('"price_scale": 2')
    expect(body).not.toContain('contract_size')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-result-release').text()).toBe('rel-0042')
    expect(q(w, 'catalog-registered').text()).toContain('已登记（未上币）。可在列表中对该合约点「上币」。')
    expect(q(w, 'catalog-published').text()).toContain('已发布')
    expect(has(w, 'catalog-listed-next')).toBe(false)
    expect(w.text()).not.toContain('已生效')
    expect(has(w, 'catalog-adoption-pending')).toBe(false)
    expect(q(w, 'catalog-row-NEW_USDT').text()).toContain('已登记')
    expect(has(w, 'open-delist-NEW_USDT')).toBe(false)
    expect(has(w, 'open-list-NEW_USDT')).toBe(true)
    expect(q(w, 'catalog-release-id').text()).toBe('rel-0042')
  })

  it('撮合实例留空：键入确认词后字段本身报错（不只在按钮旁写「见上方提示」）；选上后消失', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-registerInstrument').trigger('click')
    await flushPromises()
    await fillList(w, 'NEW_USDT')
    const sel = w.find('[data-testid="field-inst-matcher_instance"] select')
    expect(q(w, 'field-inst-matcher_instance').text()).not.toContain('请选择或填写拥有该合约的撮合实例')
    if (sel.exists()) await sel.setValue('')
    else await input(w, 'field-inst-matcher_instance').setValue('')
    expect(submit(w).attributes('disabled')).toBeDefined()
    expect(q(w, 'field-inst-matcher_instance').text()).toContain('请选择或填写拥有该合约的撮合实例')
    if (sel.exists()) await sel.setValue('1')
    else await input(w, 'field-inst-matcher_instance').setValue('1')
    expect(q(w, 'field-inst-matcher_instance').text()).not.toContain('请选择或填写拥有该合约的撮合实例')
  })
  it('各子系统都报告采用时逐个列出事实，不写已生效（上币回执）', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-adopted')
    await q(w, 'open-list-REG_USDT').trigger('click')
    await flushPromises()
    await fillCommon(w)
    await typeConfirm(w, 'REG_USDT')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-adoption-summary').text()).toBe('所列 4 个子系统均已采用该发布（release_id 一致）。')
    expect(q(w, 'catalog-adoption-riskd').text()).toMatch(/^riskd：已采用（.+）$/)
    expect(q(w, 'catalog-adoption-facts').findAll('li')).toHaveLength(4)
    expect(w.text()).not.toContain('已生效')
    expect(has(w, 'catalog-adoption-pending')).toBe(false)
  })

  it('撮合实例一列：目录给出的归属原样显示', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'catalog-instance-BTC_USDT').text()).toBe('1')
    expect(q(w, 'catalog-instance-REG_USDT').text()).toBe('1')
  })

  it('「可以恢复」只是一行提示：全部就绪才出现，措辞是「均已就绪」不是「已生效」，也从不挡住「继续交易」按钮（Q4）', async () => {
    const adopted = await open(ADMIN, 'catalog-adopted')
    expect(has(adopted.wrapper, 'catalog-resume-hint-BNB_USDT')).toBe(true)
    expect(q(adopted.wrapper, 'catalog-resume-hint-BNB_USDT').text()).toContain('均已就绪')
    expect(q(adopted.wrapper, 'catalog-resume-hint-BNB_USDT').text()).not.toContain('已生效')
    expect(has(adopted.wrapper, 'catalog-resume-hint-BTC_USDT'), '没有被暂停的合约不提示').toBe(false)
    expect(has(adopted.wrapper, 'catalog-resume-hint-REG_USDT'), '只登记未上币的不提示').toBe(false)
    adopted.wrapper.unmount()
    const none = await open()
    expect(has(none.wrapper, 'catalog-resume-hint-BNB_USDT'), '没有任何订阅端报告采用时不提示').toBe(false)
  })

  it('业务拒绝：symbol_exists、invalid_instrument 具名；没有新 release', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-registerInstrument').trigger('click')
    await flushPromises()
    await fillList(w, 'BTC_USDT')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-refused-symbol_exists').text()).toContain('合约已存在')
    expect(q(w, 'catalog-release-id').text()).toBe('rel-0041')
  })

  it('not_supported 是具名非错误', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-not-supported')
    await q(w, 'open-registerInstrument').trigger('click')
    await flushPromises()
    await fillList(w, 'NEW_USDT')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-not-supported-result').text()).toContain('什么都没有发生')
  })

  it('9001 catalog_unknown：保守说结果未知，同键重试收口（replayed）', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-registerInstrument').trigger('click')
    await flushPromises()
    await fillList(w, 'FLAKY_USDT')
    await submit(w).trigger('click')
    await flushPromises()
    expect(w.text()).toContain('结果未知：同一键可重试收口，请先重读目录')
    const replay = w.get('[data-testid="danger-replay"]')
    await replay.trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    expect(q(w, 'catalog-row-FLAKY_USDT').exists()).toBe(true)
  })
})

describe('上币', () => {
  it('已登记的行点「上币」：高危告警、风险参数已预填（细节见 ListRisk.test.ts），键入确认＝合约名；上币后状态变已上币、出现「下币」、待采用', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-list-REG_USDT').trigger('click')
    await flushPromises()
    expect(q(w, 'list-high-risk').text()).toContain('上币本身不开放交易：新上市的合约在各风控组里是暂停的')
    expect(q(w, 'list-high-risk').text()).toContain('只有以 USDT 计价并结算的线性永续合约可以上币')
    expect(q(w, 'list-symbol').text()).toBe('REG_USDT')
    await fillCommon(w)
    expect(submit(w).attributes('disabled')).toBeDefined()
    await typeConfirm(w, 'REG_USDT')
    const req = w.get('[data-testid="danger-request"]').text()
    expect(req).toContain('/api/pri/v1/admin/instruments/REG_USDT/list')
    expect(req).not.toContain('"instrument"')
    expect(req).toContain('"risk"')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-published').text()).toContain('已发布')
    expect(q(w, 'catalog-adoption-pending').text()).toContain('尚无子系统报告采用')
    expect(q(w, 'catalog-listed-next').text()).toContain('设置标记价')
    expect(q(w, 'catalog-listed-next').text()).toContain('恢复该合约的交易')
    expect(w.text()).not.toContain('已生效')
    expect(q(w, 'catalog-row-REG_USDT').text()).toContain('已上币')
    expect(q(w, 'catalog-public-REG_USDT').text()).toContain('待采用')
    expect(has(w, 'open-delist-REG_USDT')).toBe(true)
    expect(has(w, 'open-list-REG_USDT')).toBe(false)
  })

  it('业务拒绝：未登记（not_registered）、已上币（already_listed）具名中文文案', async () => {
    const refused = (reason: string) => mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: reason }] }), { operationId: 'listInstrument' })
    const plug = createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': zhCN, en } })
    const text = (r: string) => mount(CatalogResult, { props: { info: refused(r) }, global: { plugins: [plug] } }).text()
    expect(text('not_registered')).toContain('该合约尚未登记，请先登记')
    expect(text('already_listed')).toContain('该合约已上币')
  })
})

describe('下币', () => {
  it('对话框：引导文案与两个跳转链接（带合约预选）；登记后目录状态变为下币中', async () => {
    const { wrapper: w, router } = await open()
    await q(w, 'open-delist-BTC_USDT').trigger('click')
    await flushPromises()
    expect(q(w, 'delist-guide').text()).toContain('下币登记只是目录登记')
    expect(q(w, 'delist-guide').text()).toContain('只许平仓')
    expect(q(w, 'delist-guide').text()).toContain('摘牌结算价')
    expect(q(w, 'delist-link-closeonly').attributes('href')).toContain('/trading?instrument=BTC_USDT&open=closeOnly')
    expect(q(w, 'delist-link-settlement').attributes('href')).toContain('/pricing?instrument=BTC_USDT&open=setSettlement')
    await fillCommon(w)
    await typeConfirm(w, 'BTC_USDT')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('"mode": "delisting"')
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    expect(q(w, 'catalog-row-BTC_USDT').text()).toContain('下币登记中')
    void router
  })

  it('步骤是封闭集合 {delisting, delisted}：下拉只有这两项，默认 delisting；有序提示写明 delisting → 仅平仓 → 结算价 → delisted', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-delist-ETH_USDT').trigger('click')
    await flushPromises()
    const sel = w.get('[data-testid="field-delist-mode"] select')
    expect(sel.findAll('option').map((o) => o.attributes('value'))).toEqual(['delisting', 'delisted'])
    expect((sel.element as HTMLSelectElement).value).toBe('delisting')
    const hint = q(w, 'delist-order-hint').text()
    expect(hint.indexOf('delisting')).toBeLessThan(hint.indexOf('仅平仓'))
    expect(hint.indexOf('仅平仓')).toBeLessThan(hint.indexOf('摘牌结算价'))
    expect(hint.indexOf('摘牌结算价')).toBeLessThan(hint.indexOf('delisted'))
    await fillCommon(w)
    await typeConfirm(w, 'ETH_USDT')
    await sel.setValue('delisted')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('"mode": "delisted"')
    await sel.setValue('delisting')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('"mode": "delisting"')
  })

  it('完成摘牌：下币中的行预选 delisted，键入确认＝合约名，成功后状态变已摘牌、不再有按钮', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-delist-done-OLD_USDT').trigger('click')
    await flushPromises()
    expect((w.get('[data-testid="field-delist-mode"] select').element as HTMLSelectElement).value).toBe('delisted')
    expect(q(w, 'delist-symbol').text()).toBe('OLD_USDT')
    await fillCommon(w)
    expect(submit(w).attributes('disabled')).toBeDefined()
    await typeConfirm(w, 'OLD_USDT')
    const req = w.get('[data-testid="danger-request"]').text()
    expect(req).toContain('/api/pri/v1/admin/instruments/OLD_USDT/delist')
    expect(req).toContain('"mode": "delisted"')
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'catalog-published')).toBe(true)
    expect(q(w, 'catalog-row-OLD_USDT').text()).toContain('已摘牌')
    expect(has(w, 'open-delist-done-OLD_USDT')).toBe(false)
  })

  it('顺序不对的拒绝具名：已上币的合约直接选 delisted → not_delisting 的中文文案，目录状态不变', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-delist-ETH_USDT').trigger('click')
    await flushPromises()
    await fillCommon(w)
    await typeConfirm(w, 'ETH_USDT')
    await w.get('[data-testid="field-delist-mode"] select').setValue('delisted')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'catalog-refused-not_delisting').text()).toContain('还不在下币中')
    expect(q(w, 'catalog-row-ETH_USDT').text()).toContain('已上币')
  })
})

describe('拒绝原因词的文案', () => {
  const refused = (reason: string) => mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: reason }] }), { operationId: 'delistInstrument' })
  const render = (locale: 'zh-CN' | 'en', r: string) => mount(CatalogResult, { props: { info: refused(r) }, global: { plugins: [createI18n({ legacy: false, locale, messages: { 'zh-CN': zhCN, en } })] } }).text()

  it('契约里的每个原因词，中文和英文都有专门文案（不是裸词、不是兜底「目录给出的原因」）', () => {
    for (const r of [...KNOWN_REFUSALS, ...GATE_REFUSALS]) {
      for (const [locale, fallback] of [['zh-CN', '目录给出的原因'], ['en', 'Reason given by the catalog']] as const) {
        const text = render(locale, r)
        expect(text, `${locale} ${r}`).toContain(r)
        expect(text, `${locale} ${r}`).not.toContain(fallback)
      }
    }
  })
  it('final_delist_unsupported：说人话（风控集群尚不支持终态摘牌），并说明目录没变；不是裸词', () => {
    expect(render('zh-CN', 'final_delist_unsupported')).toContain('当前部署缺少终态下架专用权限或成员配置')
    expect(render('zh-CN', 'final_delist_unsupported')).toContain('目录没有任何变化')
    expect(render('en', 'final_delist_unsupported')).toContain('dedicated final-delisting authority configuration')
  })
  it('invalid_instrument：给出合约名规则（与后端目录的正则一致）', () => {
    const t = render('zh-CN', 'invalid_instrument')
    for (const w of ['大写字母开头', '大写字母、数字、下划线、连字符', '最长 64']) expect(t).toContain(w)
    expect(render('en', 'invalid_instrument')).toContain('uppercase letter')
  })
  it('不认识的词才走兜底，原样带出', () => {
    expect(render('zh-CN', 'brand_new_reason')).toContain('目录给出的原因：brand_new_reason')
    expect(render('en', 'brand_new_reason')).toContain('Reason given by the catalog: brand_new_reason')
  })
})

describe('目录自己的交易模式列', () => {
  it('读目录：已登记 HALTED、已上币 OPEN、下币登记与已摘牌 CLOSE_ONLY；不依赖公共合约表', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'catalog-mode-REG_USDT').text()).toContain('HALTED')
    expect(q(w, 'catalog-mode-BTC_USDT').text()).toContain('OPEN')
    expect(q(w, 'catalog-mode-OLD_USDT').text()).toContain('CLOSE_ONLY')
    expect(q(w, 'catalog-mode-LINK_USDT').text()).toContain('CLOSE_ONLY')
    // 实时交易状态（公共表）仍是另一列：已登记的合约不在公共表里，那一列是「—」，模式列照样有值
    expect(q(w, 'catalog-trading-REG_USDT').text()).toBe('—')
    // 两列的列头都带同一句区分提示
    for (const c of ['tradingMode', 'tradingState']) expect(q(w, `catalog-col-${c}`).attributes('title')).toContain('运营登记的意图')
    expect(q(w, 'catalog-col-base').attributes('title')).toBeUndefined()
  })
})

describe('完成摘牌说明各所有者确认顺序', () => {
  it('下币中的行上，「完成摘牌」按钮带说明；下币对话框选 delisted 时有提醒条', async () => {
    const { wrapper: w } = await open()
    const btn = q(w, 'open-delist-done-OLD_USDT')
    expect(btn.exists()).toBe(true)
    expect(btn.attributes('title')).toContain('全部投票成员')
    await btn.trigger('click')
    await flushPromises()
    expect(has(w, 'delist-final-unsupported')).toBe(true)
    expect(q(w, 'delist-final-unsupported').text()).toContain('全部投票成员')
  })
})

describe('下币引导的跳转：预填、不自动执行', () => {
  it('交易控制：?open=closeOnly&instrument= 打开只许平仓表单并预填合约，查询被清掉；没写权限不打开', async () => {
    const m = await mountApp('/trading?open=closeOnly&instrument=BTC_USDT', { token: 'mock:emergency-stopper' })
    await flushPromises()
    expect(has(m.wrapper, 'danger-dialog')).toBe(true)
    expect(m.wrapper.get('[data-testid="danger-request"]').text()).toContain('"instrument": "BTC_USDT"')
    expect(m.wrapper.get('[data-testid="danger-submit"]').attributes('disabled')).toBeDefined()
    expect(m.router.currentRoute.value.query).toEqual({})
    const ro = await mountApp('/trading?open=closeOnly&instrument=BTC_USDT', { token: 'mock:resumer' })
    await flushPromises()
    expect(has(ro.wrapper, 'danger-dialog')).toBe(false)
  })
  it('价格与结算：?open=setSettlement&instrument= 打开摘牌结算价表单并预填合约', async () => {
    const m = await mountApp('/pricing?open=setSettlement&instrument=BNB_USDT', { token: 'mock:settler' })
    await flushPromises()
    expect(m.wrapper.get('[data-testid="danger-request"]').text()).toContain('"symbol": "BNB_USDT"')
    expect(m.router.currentRoute.value.query).toEqual({})
  })
})

describe('暂停交易／继续交易（按合约）', () => {
  it('有 trade.stop：交易中的已上币合约显示「暂停交易」，已暂停的不显示；已登记的行没有', async () => {
    const { wrapper: w } = await open('mock:emergency-stopper')
    expect(has(w, 'open-halt-BTC_USDT')).toBe(true)
    expect(has(w, 'open-halt-BNB_USDT')).toBe(false) // HALTED
    expect(has(w, 'open-resume-BNB_USDT')).toBe(false) // 没有 trade.resume
    expect(has(w, 'open-halt-REG_USDT')).toBe(false) // 已登记、不在公共合约表
    expect(has(w, 'open-halt-LINK_USDT')).toBe(false)
    expect(has(w, 'open-registerInstrument')).toBe(false)
    expect(q(w, 'catalog-trading-BTC_USDT').text()).toContain('交易中')
    expect(q(w, 'catalog-trading-BNB_USDT').text()).toContain('已暂停')
  })

  it('有 trade.resume：已暂停与只许平仓的合约显示「继续交易」，交易中的不显示', async () => {
    const { wrapper: w } = await open('mock:resumer')
    expect(has(w, 'open-resume-BNB_USDT')).toBe(true)
    expect(has(w, 'open-resume-XRP_USDT')).toBe(true)
    expect(has(w, 'open-resume-BTC_USDT')).toBe(false)
    expect(has(w, 'open-halt-BTC_USDT')).toBe(false)
  })

  it('暂停：沿用交易控制的按合约接口，预填合约，告警说明不是子系统进程暂停，键入确认＝合约符号', async () => {
    const { wrapper: w } = await open('mock:emergency-stopper')
    await q(w, 'open-halt-BTC_USDT').trigger('click')
    await flushPromises()
    expect(q(w, 'control-warn').text()).toContain('按合约暂停交易（进入定序，所有成员同序执行）；不是暂停子系统进程')
    await fillCommon(w)
    expect(submit(w).attributes('disabled')).toBeDefined()
    await typeConfirm(w, 'BTC_USDT')
    const req = w.get('[data-testid="danger-request"]').text()
    expect(req).toContain('/api/pri/v1/admin/trading/halt')
    expect(req).toContain('"scope": "instrument"')
    expect(req).toContain('"instrument": "BTC_USDT"')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await submit(w).trigger('click')
    await flushPromises()
    expect(has(w, 'danger-dialog')).toBe(true)
  })

  it('继续：走 trading/resume（scope instrument），不带 confirm', async () => {
    const { wrapper: w } = await open('mock:resumer')
    await q(w, 'open-resume-BNB_USDT').trigger('click')
    await flushPromises()
    await fillCommon(w)
    await typeConfirm(w, 'BNB_USDT')
    const req = w.get('[data-testid="danger-request"]').text()
    expect(req).toContain('/api/pri/v1/admin/trading/resume')
    expect(req).toContain('"scope": "instrument"')
    expect(req).toContain('"instrument": "BNB_USDT"')
    expect(req).not.toContain('confirm')
  })

  it('页内一句说明与「子系统」页进程暂停的区别', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'catalog-control-note').text()).toContain('「子系统」页的暂停只停子系统进程')
  })
})


it('目录已发布后显示各权威成员的交付状态', () => {
  const response = { replayed: false, derived_request_id: 'req', ref: 'INC', applied: true, result: 'applied' as const, release_id: '18', published: true, finalization: 'pending' as const }
  const w = mount(CatalogResult, { props: { response }, global: { plugins: [createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': zhCN, en } })] } })
  expect(w.get('[data-testid="catalog-finalization"]').text()).toContain('等待')
})
