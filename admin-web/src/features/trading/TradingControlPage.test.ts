import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved, UNRESOLVED_KEY } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const TOKEN_STOP = 'mock:emergency-stopper'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = TOKEN_STOP, scenario?: string, api?: AdminApi) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/trading', { token, ...(api ? { api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'status-group-1') || has(m.wrapper, 'status-read-failed')).toBe(true))
  await flushPromises()
  return m
}
async function setField(w: W, id: string, v: string) {
  await w.get(`[data-testid="${id}"] ${id === 'field-reason' ? 'textarea' : id === 'field-instrument' && has(w, 'field-instrument') && w.find('[data-testid="field-instrument"] select').exists() ? 'select' : 'input'}`).setValue(v)
}
async function fillAndConfirm(w: W, word: string, o: { ref?: string; reason?: string } = {}) {
  await setField(w, 'field-ref', o.ref ?? 'INC-42')
  await setField(w, 'field-reason', o.reason ?? '演练')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}
const submitBtn = (w: W) => w.get('[data-testid="danger-submit"]')

describe('交易控制页：按功能档位显隐入口', () => {
  it('emergency-stopper：只有停止类入口；恢复与受理开启区块只给说明，没有按钮', async () => {
    const { wrapper: w } = await open()
    for (const id of ['haltAll', 'haltInstrument', 'closeOnly', 'serviceClose']) expect(has(w, `open-${id}`), id).toBe(true)
    for (const id of ['resumeAll', 'resumeInstrument', 'loosenToCloseOnly', 'serviceOpen']) expect(has(w, `open-${id}`), id).toBe(false)
    expect(q(w, 'noaccess-resume').text()).toContain('入口已隐藏')
    expect(q(w, 'noaccess-serviceOpen').exists()).toBe(true)
    expect(has(w, 'noaccess-halt')).toBe(false)
    expect(has(w, 'read-only-notice')).toBe(false)
  })

  it('resumer：只有恢复／受理开启入口', async () => {
    const { wrapper: w } = await open('mock:resumer')
    for (const id of ['resumeAll', 'resumeInstrument', 'loosenToCloseOnly', 'serviceOpen']) expect(has(w, `open-${id}`), id).toBe(true)
    for (const id of ['haltAll', 'haltInstrument', 'closeOnly', 'serviceClose']) expect(has(w, `open-${id}`), id).toBe(false)
    expect(has(w, 'noaccess-halt')).toBe(true)
  })

  it('两个档位都有：全部入口', async () => {
    const { wrapper: w } = await open('mock:emergency-stopper,resumer')
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(8)
  })

  function withTiers(token: string, tiers: Record<string, 'none' | 'read' | 'write'>): AdminApi {
    const base = createMockApi(() => token)
    return { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: tiers[f.id] ?? f.tier })) }) }
  }

  it('trade.resume 只有 read 档：不渲染恢复类写入口（trade.stop 的照常）', async () => {
    const { wrapper: w } = await open(TOKEN_STOP, undefined, withTiers(TOKEN_STOP, { 'trade.stop': 'write', 'trade.resume': 'read' }))
    expect(has(w, 'open-haltAll')).toBe(true)
    for (const id of ['resumeAll', 'resumeInstrument', 'loosenToCloseOnly', 'serviceOpen']) expect(has(w, `open-${id}`), id).toBe(false)
    expect(has(w, 'noaccess-resume')).toBe(true)
  })

  it('两个档位都只有 read：不渲染任何写入口，显示只读提示条', async () => {
    const { wrapper: w } = await open(TOKEN_STOP, undefined, withTiers(TOKEN_STOP, { 'trade.stop': 'read', 'trade.resume': 'read' }))
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
    expect(q(w, 'read-only-notice').text()).toContain('只有只读权限')
    expect(has(w, 'status-group-1')).toBe(true) // 状态仍可看
  })

  it('none 档：进 forbidden，页面不渲染', async () => {
    const { router, wrapper: w } = await mountApp('/trading', { token: 'mock:risk-reader' })
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('forbidden')
    expect(has(w, 'trading-control-page')).toBe(false)
  })

  it('顶部状态来自 state：每组就绪与停止状态、取样时间', async () => {
    const { wrapper: w } = await open(TOKEN_STOP, 'halt')
    const g1 = q(w, 'status-group-1').text()
    expect(g1).toContain('就绪')
    expect(g1).toContain('平台级停止')
    expect(g1).toContain('受理开')
    expect(has(w, 'status-sampled')).toBe(true)
  })
})

describe('暂停全平台：完整流程', () => {
  it('输错确认词不能提交；输对才能；成功后全部确认；请求体带 HALT-ALL 且不含令牌', async () => {
    const { wrapper: w, session } = await open()
    await q(w, 'open-haltAll').trigger('click')
    expect(has(w, 'danger-dialog')).toBe(true)
    expect(w.get('[role="dialog"]').text()).toContain('暂停全平台新委托')
    // 影响说明：三级列表，平台级高亮「本次」
    expect(q(w, 'danger-impact').text()).toContain('用户的任何指令都不通过')
    expect(w.get('[data-level="platform"]').attributes('data-current')).toBe('true')
    expect(w.get('[data-level="instrument"]').attributes('data-current')).toBe('false')
    expect(submitBtn(w).attributes('disabled')).toBeDefined()
    await fillAndConfirm(w, 'halt-all')
    expect(submitBtn(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="danger-confirm-input"] input').setValue('HALT-ALL')
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
    const summary = q(w, 'danger-request').text()
    expect(summary).toContain('POST /api/pri/v1/admin/trading/halt')
    expect(summary).toContain('"scope": "all"')
    expect(summary).toContain('"confirm": "HALT-ALL"')
    expect(summary).not.toContain(session.loginName ?? 'no-token')
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
    expect(q(w, 'outcome-1').text()).toContain('已生效')
    expect(q(w, 'outcome-2').text()).toContain('已生效')
    expect(has(w, 'danger-submit')).toBe(false) // 已做完，不能再提交
    // 提交按钮消失后焦点不能丢到 body（否则 Esc 与 Tab 陷阱都失效）：落在对话框内的「关闭」按钮
    expect(document.activeElement).toBe(q(w, 'danger-close').element)
  })

  it('校验错误具名：ref 超 64 字节、reason 含控制字符', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-haltAll').trigger('click')
    await setField(w, 'field-ref', '事'.repeat(22))
    await setField(w, 'field-reason', 'a\u0001b')
    expect(q(w, 'field-ref').text()).toContain('引用最多 64 字节')
    expect(q(w, 'field-reason').text()).toContain('原因不能含控制字符')
  })

  it('状态读不到：显示「当前状态读取失败」与「无法显示当前状态」，但不阻塞提交', async () => {
    const { wrapper: w } = await open(TOKEN_STOP, 'down')
    await q(w, 'open-haltAll').trigger('click')
    const s = q(w, 'danger-status')
    expect(s.attributes('data-failed')).toBe('true')
    expect(s.text()).toContain('当前状态读取失败')
    expect(s.text()).toContain('无法显示当前状态')
    await fillAndConfirm(w, 'HALT-ALL')
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
  })
})

describe('其余入口的请求与确认词', () => {
  it('普通恢复：请求摘要里没有 confirm、没有 to_close_only；确认词是目标组', async () => {
    const { wrapper: w } = await open('mock:resumer')
    await q(w, 'open-resumeAll').trigger('click')
    expect(q(w, 'danger-impact').text()).toContain('只清除平台级停止，不清除单个合约的停止')
    await fillAndConfirm(w, 'all')
    const s = q(w, 'danger-request').text()
    expect(s).toContain('POST /api/pri/v1/admin/trading/resume')
    expect(s).not.toContain('confirm')
    expect(s).not.toContain('to_close_only')
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
  })

  it('放松为只许平仓：按合约；摘要带 to_close_only 与 LOOSEN-HALT；要键入 LOOSEN-HALT', async () => {
    const { wrapper: w } = await open('mock:resumer')
    await q(w, 'open-loosenToCloseOnly').trigger('click')
    await vi.waitFor(() => expect(w.find('[data-testid="field-instrument"] select').exists()).toBe(true))
    await setField(w, 'field-instrument', 'BTC_USDT')
    await fillAndConfirm(w, 'LOOSEN-HALT')
    const s = q(w, 'danger-request').text()
    expect(s).toContain('"to_close_only": true')
    expect(s).toContain('"confirm": "LOOSEN-HALT"')
    expect(s).toContain('"instrument": "BTC_USDT"')
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
  })

  it('单合约操作：键入合约号才能提交；close-only 的请求只带合约', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-closeOnly').trigger('click')
    await vi.waitFor(() => expect(w.find('[data-testid="field-instrument"] select').exists()).toBe(true))
    await setField(w, 'field-instrument', 'ETH_BTC')
    await fillAndConfirm(w, 'BTC_USDT')
    expect(submitBtn(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="danger-confirm-input"] input').setValue('ETH_BTC')
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
    expect(q(w, 'danger-impact').text()).toContain('仅接受只减仓委托')
    expect(w.get('[data-level="close_only"]').attributes('data-current')).toBe('true')
    expect(q(w, 'danger-request').text()).not.toContain('confirm')
  })

  it('关闭受理：说明写明用户会看到 9003、是维护用；摘要带 CLOSE-SERVICE（单组也带）', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-serviceClose').trigger('click')
    expect(q(w, 'danger-impact').text()).toContain('9003')
    expect(q(w, 'danger-impact').text()).toContain('维护用')
    await setField(w, 'field-group', '1')
    expect(q(w, 'danger-request').text()).toContain('"confirm": "CLOSE-SERVICE"')
  })
})

describe('结果与失败', () => {
  async function runHalt(scenario: string, token = TOKEN_STOP) {
    const m = await open(token, scenario)
    await q(m.wrapper, 'open-haltAll').trigger('click')
    await fillAndConfirm(m.wrapper, 'HALT-ALL')
    await submitBtn(m.wrapper).trigger('click')
    await flushPromises()
    return m
  }

  it('部分 pending（9006）：写「部分生效，后台仍在重发」，不写全部确认；页面出现未决请求提示', async () => {
    const { wrapper: w } = await runHalt('write-partial')
    expect(q(w, 'partial-alert').text()).toContain('部分生效，后台仍在重发')
    expect(q(w, 'danger-result').text()).not.toContain('全部确认')
    expect(q(w, 'outcome-1').text()).toContain('已生效')
    expect(q(w, 'outcome-2').text()).toContain('待生效')
    expect(q(w, 'unresolved-count').text()).toContain('有 1 条未决请求')
    // 可『取消该意图』：pending.cancel 与 trade.stop 都是 write
    expect(has(w, 'cancel-intent-adm-xxxxxx-g2')).toBe(false)
    expect(w.findAll('[data-testid^="cancel-intent-"]')).toHaveLength(1)
    expect(has(w, 'go-pending')).toBe(true)
  })

  it('混合结果（9006，有 applied 无 pending）：终局，确认输入与提交按钮消失，只剩关闭', async () => {
    const { wrapper: w } = await runHalt('write-mixed')
    expect(has(w, 'danger-mixed-final')).toBe(true)
    expect(has(w, 'danger-confirm-input')).toBe(false)
    expect(has(w, 'danger-submit')).toBe(false)
    expect(has(w, 'danger-close')).toBe(true)
    expect(w.get('[data-testid="field-ref"] input').attributes('disabled')).toBeDefined()
  })

  it('全不可达（9001 逐组数组）：待生效，后台重发中；不出现「未发出」，不引导换新键', async () => {
    const { wrapper: w } = await runHalt('write-unreachable-all')
    const r = q(w, 'danger-result').text()
    expect(r).toContain('待生效，后台重发中')
    expect(r).not.toContain('未发出')
    expect(r).not.toContain('会换新键') // 不引导换新键重提（文案里的「不要换新键」是警告）
    expect(r).not.toContain('重新确认并提交')
    expect(r).not.toContain('全部确认')
    expect(q(w, 'danger-advice').text()).toContain('不要换新键')
    expect(has(w, 'go-pending')).toBe(true)
  })

  it('审计降级：halt 仍放行并显示页头红色横幅；其他写被拒＝确定未发出', async () => {
    const { wrapper: w } = await runHalt('write-audit-degraded')
    expect(q(w, 'control-audit-banner').text()).toContain('只有 trading.halt 仍然放行')
    expect(q(w, 'outcome-headline').text()).toContain('全部确认')
  })

  it('审计降级后重放：其他写首次＝确定未发出，页头横幅出现', async () => {
    const { wrapper: w } = await open(TOKEN_STOP, 'write-audit-degraded')
    await q(w, 'open-serviceClose').trigger('click')
    await fillAndConfirm(w, 'CLOSE-SERVICE')
    await submitBtn(w).trigger('click')
    await flushPromises()
    expect(q(w, 'result-audit_degraded').text()).toContain('确定未发出')
    expect(has(w, 'control-audit-banner')).toBe(true)
    await submitBtn(w).trigger('click') // 确定没发出的再试，仍是未发出，不算重放
    await flushPromises()
    expect(q(w, 'result-audit_degraded').text()).toContain('确定未发出')
    expect(has(w, 'result-audit_degraded_replay')).toBe(false)
  })

  it('6003：双击提示；3014：显示等待时间；2014：就地提示，不踢出', async () => {
    const m6003 = await runHalt('write-6003')
    expect(q(m6003.wrapper, 'result-key_busy').text()).toContain('请不要重复点击')
    document.body.innerHTML = ''
    const m3014 = await runHalt('write-3014')
    expect(q(m3014.wrapper, 'result-rate_limited').text()).toContain('2000 毫秒')
    document.body.innerHTML = ''
    const m2014 = await runHalt('write-2014')
    expect(q(m2014.wrapper, 'result-forbidden').text()).toContain('2014')
    expect(m2014.session.authenticated).toBe(true)
  })

  it('2013：清会话回登录', async () => {
    const { session } = await runHalt('write-2013')
    expect(session.authenticated).toBe(false)
  })

  it('结果未知（后端不可达）：写「结果未知」，不能再提交，只能原键重放；刷新后（记录在存储里）页面顶部提示', async () => {
    const { wrapper: w, session } = await runHalt('write-down')
    expect(q(w, 'result-unreachable').text()).toContain('结果未知')
    expect(has(w, 'danger-submit')).toBe(false)
    expect(has(w, 'danger-replay')).toBe(true)
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')).toHaveLength(1)
    // 令牌不入任何浏览器存储：用登录后的真实令牌字符串扫描存储内容
    const token = 'mock:emergency-stopper'
    expect(session.loginName).toBe(token)
    for (const st of [sessionStorage, localStorage]) {
      for (let i = 0; i < st.length; i++) expect(st.getItem(st.key(i) ?? '') ?? '').not.toContain(token)
    }
    // 关掉再开同一入口：被挡住，只有重放
    await q(w, 'danger-close').trigger('click')
    await q(w, 'open-haltAll').trigger('click')
    expect(q(w, 'danger-blocked').text()).toContain('同一目标有未决请求')
    expect(has(w, 'danger-submit')).toBe(false)
    expect(w.get('[data-testid="field-ref"] input').attributes('disabled')).toBeDefined()
    // 摘要显示的是记录里的原请求
    expect(q(w, 'danger-request').text()).toContain('"ref": "INC-42"')
  })

  it('审计读口不可用：没有 audit.read 的角色点「回读核对」，标注而不发请求', async () => {
    const { wrapper: w } = await runHalt('write-partial')
    await q(w, 'danger-readback').trigger('click')
    await flushPromises()
    expect(q(w, 'readback-unavailable').text()).toContain('审计读口不可用')
  })

  it('持 audit.read：回读核对显示逐组结果', async () => {
    const { wrapper: w } = await runHalt('write-partial', 'mock:emergency-stopper,auditor')
    await q(w, 'danger-readback').trigger('click')
    await flushPromises()
    expect(q(w, 'danger-readback-result').text()).toContain('待生效')
  })

  it('取消该意图：打开取消对话框，键入意图号后提交成功', async () => {
    const { wrapper: w } = await runHalt('write-partial')
    const btn = w.get('[data-testid^="cancel-intent-"]')
    const intentId = btn.attributes('data-testid')?.replace('cancel-intent-', '') ?? ''
    await btn.trigger('click')
    await flushPromises()
    const dialogs = w.findAll('[data-testid="danger-dialog"]')
    expect(dialogs).toHaveLength(2)
    const d = dialogs[1]!
    expect(d.text()).toContain('取消待生效意图')
    await d.get('[data-testid="field-ref"] input').setValue('INC-42')
    await d.get('[data-testid="field-reason"] textarea').setValue('不再需要')
    await d.get('[data-testid="danger-confirm-input"] input').setValue(intentId)
    await d.get('[data-testid="danger-submit"]').trigger('click')
    await flushPromises()
    expect(d.get('[data-testid="outcome-headline"]').text()).toContain('已取消')
  })

  it('取消入口按功能档位显隐：没有 pending.cancel 写权限就不显示', async () => {
    const base = createMockApi(() => TOKEN_STOP)
    const api: AdminApi = { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => (f.id === 'pending.cancel' ? { ...f, tier: 'read' as const } : f)) }) }
    history.replaceState({}, '', '/?scenario=write-partial')
    const m = await mountApp('/trading', { token: TOKEN_STOP, api })
    await vi.waitFor(() => expect(has(m.wrapper, 'status-group-1')).toBe(true))
    await q(m.wrapper, 'open-haltAll').trigger('click')
    await fillAndConfirm(m.wrapper, 'HALT-ALL')
    await submitBtn(m.wrapper).trigger('click')
    await flushPromises()
    expect(m.wrapper.findAll('[data-testid^="cancel-intent-"]')).toHaveLength(0)
  })
})

describe('Esc 关闭、焦点归位', () => {
  it('Esc 关闭对话框，焦点回到触发按钮', async () => {
    const { wrapper: w } = await open()
    const btn = w.get('[data-testid="open-haltAll"]')
    ;(btn.element as HTMLElement).focus()
    await btn.trigger('click')
    expect(has(w, 'danger-dialog')).toBe(true)
    await w.get('[role="dialog"]').trigger('keydown', { key: 'Escape' })
    await flushPromises()
    expect(has(w, 'danger-dialog')).toBe(false)
    expect(document.activeElement).toBe(btn.element)
  })
})
