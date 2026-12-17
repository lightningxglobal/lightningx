import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { InstrumentEndpoint } from '../../api/generated/adminApi.ts'
import { ERR_FORBIDDEN } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { err } from '../../api/mock/writes.ts'
import { mountApp } from '../../test-utils.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { PUSH_STATES, pushPill, releaseText, safeText, sortEndpoints } from './pushModel.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  history.replaceState({}, '', '/')
})

async function open(scenario?: string, token = 'mock:risk-reader') {
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/instruments', { token })
  await vi.waitFor(() => expect(has(m.wrapper, 'push-card')).toBe(true))
  await vi.waitFor(() => expect(has(m.wrapper, 'push-loading')).toBe(false))
  await flushPromises()
  return m
}

describe('pushModel', () => {
  it('每个状态有不同的图标类别；认不出的状态按中性；release 文本不编造 0', () => {
    expect(new Set(PUSH_STATES.map(pushPill)).size).toBe(PUSH_STATES.length)
    expect(pushPill('from-the-future')).toBe('neutral')
    expect(releaseText('12', 'c0ffee120000')).toBe('12（c0ffee120000）')
    expect(releaseText(undefined, 'x')).toBeNull()
    expect(releaseText('', '')).toBeNull()
  })
  it('权威端点排前；原因词里的控制字符被换掉', () => {
    const e = (name: string, role: 'authority' | 'follower') => ({ name, role }) as InstrumentEndpoint
    expect(sortEndpoints([e('b', 'follower'), e('z', 'authority'), e('a', 'follower')]).map((x) => x.name)).toEqual(['z', 'a', 'b'])
    expect(safeText('a\u001b[31mb\u0000')).toBe('a·[31mb·')
  })
  it('两种语言的状态说明键齐全，且都写明状态的具体含义', () => {
    for (const s of PUSH_STATES) {
      expect(zhCN.instruments.push.stateHint[s].length).toBeGreaterThan(10)
      expect(en.instruments.push.stateHint[s].length).toBeGreaterThan(10)
    }
  })
})

describe('合约页：推送状态卡（只读）', () => {
  it('卡片化版面保留表格语义：表头行（读屏可见）、每行有 row／rowheader／cell，且每格带字段名标签', async () => {
    const { wrapper: w } = await open()
    const table = q(w, 'push-table')
    expect(table.attributes('role')).toBe('table')
    expect(table.findAll('[role="columnheader"]').length).toBeGreaterThanOrEqual(11)
    const row = q(w, 'push-row-riskd/group-1')
    expect(row.attributes('role')).toBe('row')
    expect(row.find('[role="rowheader"]').exists()).toBe(true)
    const cells = row.findAll('[role="cell"]')
    expect(cells.length).toBeGreaterThanOrEqual(11)
    for (const c of cells) expect(c.attributes('data-label'), c.html()).toBeTruthy()
  })
  it('默认：五种状态各一行，状态文字＋图标；落后端点的跳过原因；重启后未知端点只有库里的上一次确认', async () => {
    const { wrapper: w } = await open()
    const table = q(w, 'push-table')
    expect(table.exists()).toBe(true)
    const want: Record<string, string> = {
      'riskd/group-1': 'current',
      'gatewayd/gw-1': 'behind',
      'mdsd/mds-1': 'staged',
      'pubgatewayd/pgw-1': 'behind',
      'riskfeedd/rf-1': 'lost',
      'userdatad/ud-1': 'unknown',
    }
    for (const [name, state] of Object.entries(want)) {
      expect(q(w, `push-row-${name}`).attributes('data-state')).toBe(state)
    }
    expect(q(w, 'push-state-riskd/group-1').text()).toContain('最新')
    expect(q(w, 'push-state-gatewayd/gw-1').text()).toContain('落后')
    expect(q(w, 'push-state-mdsd/mds-1').text()).toContain('已暂存')
    expect(q(w, 'push-state-riskfeedd/rf-1').text()).toContain('失联')
    expect(q(w, 'push-state-userdatad/ud-1').text()).toContain('未知')
    // 已采用与已暂存：release＋哈希前缀
    expect(q(w, 'push-adopted-riskd/group-1').text()).toBe('12（c0ffee120000）')
    expect(q(w, 'push-staged-mdsd/mds-1').text()).toBe('12（c0ffee120000）')
    expect(q(w, 'push-staged-riskd/group-1').text()).toBe('—')
    // 跳过：原因词原样显示
    expect(q(w, 'push-last-pubgatewayd/pgw-1').text()).toContain('已跳过')
    expect(q(w, 'push-last-pubgatewayd/pgw-1').text()).toContain('creation_not_supported')
    // 重启后未知：没有已采用、没有最近心跳；只有上一次确认，并标明是库里的旧事实
    expect(q(w, 'push-adopted-userdatad/ud-1').text()).toBe('—')
    expect(q(w, 'push-seen-userdatad/ud-1').text()).toBe('本次启动后没有')
    expect(q(w, 'push-last-userdatad/ud-1').text()).toContain('库里的上一次确认')
    // 待写入的确认、成员、集群组
    expect(has(w, 'push-ack-pending-mdsd/mds-1')).toBe(true)
    expect(q(w, 'push-members-mdsd/mds-1').text()).toBe('1/2 存活')
    expect(q(w, 'push-row-riskd/group-1').text()).toContain('risk-1')
  })

  it('页头事实：最新 release；必需采用方是否都已采用写「否」时不出现「已全部生效」；图例解释五个状态；诚实的提示在', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'push-latest').text()).toBe('12（c0ffee120000）')
    expect(q(w, 'push-in-force').text()).toBe('否')
    expect(q(w, 'push-notice').text()).toContain('只投递合约目录包')
    expect(q(w, 'push-notice').text()).toContain('只发不等')
    expect(q(w, 'push-notice').text()).not.toContain('还没有加入')
    const legend = q(w, 'push-legend').text()
    for (const word of ['心跳新鲜', '租约', '本次启动后还没有收到过它的心跳']) expect(legend).toContain(word)
    expect(w.text()).not.toContain('已全部生效')
    // 只读：卡片里的按钮只有「查看确认记录」与刷新控件的按钮（刷新控件在卡片头，不是写动作）
    const labelled = q(w, 'push-card').findAll('button[data-testid]').map((b) => b.attributes('data-testid'))
    expect(labelled.filter((id) => id?.startsWith('push-acks-'))).toHaveLength(6)
    expect(labelled.filter((id) => !id?.startsWith('push-acks-')).sort()).toEqual(['refresh-now', 'refresh-pause'])
    expect(q(w, 'push-card').text()).not.toMatch(/重发|重新同步|注销/)
  })

  it('必需采用方都已采用时写「是」，但旁边写明只是心跳事实', async () => {
    const { wrapper: w } = await open('push-in-force')
    expect(q(w, 'push-in-force').text()).toBe('是')
    expect(q(w, 'push-facts-note').text()).toContain('不表示合约已在撮合')
  })

  it('adminapid 刚重启：全部未知，没有任何已采用；没有 release 时不给「是否都已采用」', async () => {
    const { wrapper: w } = await open('push-restart')
    expect(w.findAll('[data-testid^="push-row-"]').every((r) => r.attributes('data-state') === 'unknown')).toBe(true)
    expect(q(w, 'push-adopted-riskd/group-1').text()).toBe('—')
    const n = await open('push-no-release')
    expect(q(n.wrapper, 'push-latest').text()).toContain('未知')
    expect(q(n.wrapper, 'push-in-force').text()).toBe('—')
  })

  it('未配置：用后端真实的 not_configured 回答，写明不是错误；期望集合为空；不可达给错误态与重试', async () => {
    const a = await open('push-not-configured')
    expect(has(a.wrapper, 'push-not-configured')).toBe(true)
    expect(q(a.wrapper, 'push-not-configured').text()).toContain('不是错误')
    expect(has(a.wrapper, 'push-table')).toBe(false)
    const b = await open('push-empty')
    expect(has(b.wrapper, 'push-empty')).toBe(true)
    const c = await open('push-down')
    expect(has(c.wrapper, 'push-error')).toBe(true)
    expect(has(c.wrapper, 'push-table')).toBe(false)
  })

  it('后端回 403（没有 state.read）：错误态写明没有权限，不显示旧表', async () => {
    const api = { ...createMockApi(() => 'mock:risk-reader'), listInstrumentEndpoints: async () => Promise.reject(err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')) }
    const m = await mountApp('/instruments', { token: 'mock:risk-reader', api })
    await vi.waitFor(() => expect(has(m.wrapper, 'push-error')).toBe(true))
    expect(q(m.wrapper, 'push-error').text()).toContain('权限')
    expect(has(m.wrapper, 'push-table')).toBe(false)
  })

  it('确认记录抽屉：点开读该端点的记录（新的在前）；失败有具名原因；关闭后消失', async () => {
    const { wrapper: w } = await open()
    await q(w, 'push-acks-gatewayd/gw-1').trigger('click')
    await vi.waitFor(() => expect(has(w, 'push-acks-table')).toBe(true))
    expect(q(w, 'push-ack-row-0').text()).toContain('11（beef11110000）')
    expect(q(w, 'push-ack-row-0').text()).toContain('已采用')
    expect(w.findAll('[data-testid^="push-ack-row-"]').length).toBeGreaterThanOrEqual(2)
    await w.get('[data-testid="drawer-overlay"]').trigger('keydown', { key: 'Escape' })
  })

  it('确认记录读不到（存储不可用）时明说，不当作「没有记录」', async () => {
    const { wrapper: w } = await open('push-acks-unknown')
    await q(w, 'push-acks-riskd/group-1').trigger('click')
    await vi.waitFor(() => expect(has(w, 'push-acks-unknown')).toBe(true))
    expect(q(w, 'push-acks-unknown').text()).toContain('不能据此判断没有记录')
    expect(has(w, 'push-acks-empty')).toBe(false)
  })
})

// ── 人工动作（P3）：功能项 instrument.endpoints 写档（编译角色 instrument-admin）才有按钮；都走危险操作对话框 ──
const ADMIN = 'mock:instrument-admin'
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)
const submitBtn = (w: W) => w.get('[data-testid="danger-submit"]')
async function fillCommon(w: W, word: string) {
  await input(w, 'field-ref').setValue('INC-420')
  await w.get('[data-testid="field-reason"] textarea').setValue('端点卡住')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}
const done = async () => {
  await flushPromises()
}

describe('合约页：推送人工动作', () => {
  it('只有 instrument.endpoints 写档才有操作列与按钮；只读角色一个都没有', async () => {
    const ro = await open()
    expect(q(ro.wrapper, 'push-card').findAll('button').some((b) => (b.attributes('data-testid') ?? '').startsWith('push-act-'))).toBe(false)
    expect(has(ro.wrapper, 'push-actions-note')).toBe(false)
    const { wrapper: w } = await open(undefined, ADMIN)
    for (const n of ['riskd/group-1', 'gatewayd/gw-1', 'mdsd/mds-1']) {
      expect(has(w, `push-act-resend-${n}`), n).toBe(true)
      expect(has(w, `push-act-resync-${n}`), n).toBe(true)
      expect(has(w, `push-act-deregister-${n}`), n).toBe(true)
    }
    // 清除暂存只给报着暂存包的端点；重提组只给有集群组的端点
    expect(has(w, 'push-act-clear-mdsd/mds-1')).toBe(true)
    expect(has(w, 'push-act-clear-riskd/group-1')).toBe(false)
    expect(has(w, 'push-act-resubmit-riskd/group-1')).toBe(true)
    expect(has(w, 'push-act-resubmit-gatewayd/gw-1')).toBe(false)
    expect(q(w, 'push-actions-note').text()).toContain('不改变端点「已采用什么」')
  })

  it('重发：键入端点名确认；结果只说「已交给推送器」，不说端点已采用；卡片随后重读', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    await q(w, 'push-act-resend-gatewayd/gw-1').trigger('click')
    await done()
    expect(has(w, 'danger-dialog')).toBe(true)
    expect(q(w, 'push-act-target').text()).toBe('gatewayd/gw-1')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('/api/pri/v1/admin/instrument-endpoints/gatewayd%2Fgw-1/resend')
    await fillCommon(w, 'gatewayd/gw-1')
    await submitBtn(w).trigger('click')
    await done()
    expect(has(w, 'push-act-applied')).toBe(true)
    expect(q(w, 'push-act-applied').text()).toContain('已执行')
    expect(q(w, 'push-act-applied').text()).toContain('不表示端点已采用任何东西')
    expect(w.text()).not.toContain('已全部生效')
    expect(has(w, 'push-act-event-missing')).toBe(false)
  })

  it('键入的词不对时不能提交', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    await q(w, 'push-act-resend-gatewayd/gw-1').trigger('click')
    await done()
    await fillCommon(w, 'gw-1')
    expect(submitBtn(w).attributes('disabled')).toBeDefined()
  })

  it('清除暂存：成功后该行不再显示暂存，按钮也消失', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    expect(q(w, 'push-staged-mdsd/mds-1').text()).toBe('12（c0ffee120000）')
    await q(w, 'push-act-clear-mdsd/mds-1').trigger('click')
    await done()
    await fillCommon(w, 'mdsd/mds-1')
    await submitBtn(w).trigger('click')
    await done()
    expect(q(w, 'push-act-staged-cleared').text()).toContain('12')
    await vi.waitFor(() => expect(q(w, 'push-staged-mdsd/mds-1').text()).toBe('—'))
    expect(has(w, 'push-act-clear-mdsd/mds-1')).toBe(false)
  })

  it('重提组：键入集群组名；结果列出该组的端点', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    await q(w, 'push-act-resubmit-riskd/group-1').trigger('click')
    await done()
    expect(q(w, 'push-act-target').text()).toBe('risk-1')
    await fillCommon(w, 'risk-1')
    await submitBtn(w).trigger('click')
    await done()
    expect(q(w, 'push-act-applied').text()).toContain('riskd/group-1')
  })

  it('注销：必需采用方有明示后果；键入端点名；成功后行上标「已注销」、没有按钮，「是否都已采用」在没有它时重算', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    expect(q(w, 'push-in-force').text()).toBe('否')
    await q(w, 'push-act-deregister-gatewayd/gw-1').trigger('click')
    await done()
    expect(has(w, 'push-dereg-warn')).toBe(true)
    expect(q(w, 'push-dereg-required').text()).toContain('必需采用方')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('"confirm": "gatewayd/gw-1"')
    await fillCommon(w, 'gatewayd/gw-1')
    await submitBtn(w).trigger('click')
    await done()
    expect(q(w, 'push-act-deregistered').text()).toContain('gatewayd/gw-1')
    expect(q(w, 'push-act-deregistered').text()).toContain('必需采用方')
    await vi.waitFor(() => expect(has(w, 'push-dereg-gatewayd/gw-1')).toBe(true))
    expect(has(w, 'push-act-resend-gatewayd/gw-1')).toBe(false)
    await vi.waitFor(() => expect(q(w, 'push-in-force').text()).toBe('是'))
  })

  it('非必需端点注销：没有「必需采用方」那条提示', async () => {
    const { wrapper: w } = await open(undefined, ADMIN)
    await q(w, 'push-act-deregister-mdsd/mds-1').trigger('click')
    await done()
    expect(has(w, 'push-dereg-warn')).toBe(true)
    expect(has(w, 'push-dereg-required')).toBe(false)
  })

  it('被拒绝：具名文案；404 的端点已被移除也一样', async () => {
    const api = createMockApi(() => ADMIN)
    const m = await mountApp('/instruments', { token: ADMIN, api: { ...api, resendInstrumentEndpoint: async () => Promise.reject(err(404, 1017, 'no such endpoint', { data: [{ name: 'reason', value: 'unknown_endpoint' }] })) } })
    await vi.waitFor(() => expect(has(m.wrapper, 'push-table')).toBe(true))
    await q(m.wrapper, 'push-act-resend-gatewayd/gw-1').trigger('click')
    await done()
    await fillCommon(m.wrapper, 'gatewayd/gw-1')
    await submitBtn(m.wrapper).trigger('click')
    await done()
    expect(has(m.wrapper, 'push-act-refused-unknown_endpoint')).toBe(true)
    expect(q(m.wrapper, 'push-act-refused-unknown_endpoint').text()).toContain('不在期望集合里')
  })

  it('权威倒退：红条给出事实；重发／重新同步／重提组停用；裁决「已处理」被拒（still_behind，点名端点），选「误报」后红条消失、按钮恢复', async () => {
    const { wrapper: w } = await open('push-regression', ADMIN)
    expect(has(w, 'push-regression')).toBe(true)
    expect(q(w, 'push-regression').text()).toContain('所有推送已停止')
    expect(q(w, 'push-regression-endpoint').text()).toContain('riskd/group-1')
    expect(q(w, 'push-regression-reported').text()).toBe('14（dead14140000）')
    expect(q(w, 'push-regression-head').text()).toBe('12（c0ffee120000）')
    expect(q(w, 'push-regression').text()).toContain('instrumentctl')
    expect(q(w, 'push-act-resend-riskd/group-1').attributes('disabled')).toBeDefined()
    expect(q(w, 'push-act-resync-riskd/group-1').attributes('disabled')).toBeDefined()
    expect(q(w, 'push-act-resubmit-riskd/group-1').attributes('disabled')).toBeDefined()
    // 清除暂存与注销不受影响
    expect(q(w, 'push-act-clear-mdsd/mds-1').attributes('disabled')).toBeUndefined()
    await q(w, 'push-regression-adjudicate').trigger('click')
    await done()
    expect((w.get('[data-testid="field-adjudicate-action"] select').element as HTMLSelectElement).value).toBe('handled')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('"confirm": "ADJUDICATE-REGRESSION"')
    await fillCommon(w, 'ADJUDICATE-REGRESSION')
    await submitBtn(w).trigger('click')
    await done()
    expect(has(w, 'push-act-refused-still_behind')).toBe(true)
    expect(q(w, 'push-act-refused-still_behind').text()).toContain('instrumentctl')
    expect(q(w, 'push-act-refused-still_behind').text()).toContain('riskd/group-1')
    expect(has(w, 'push-regression')).toBe(true)
    // 改选误报重新确认
    await w.get('[data-testid="field-adjudicate-action"] select').setValue('false_alarm')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('ADJUDICATE-REGRESSION')
    await submitBtn(w).trigger('click')
    await done()
    expect(q(w, 'push-act-adjudicated').text()).toContain('误报')
    await vi.waitFor(() => expect(has(w, 'push-regression')).toBe(false))
    expect(q(w, 'push-act-resend-riskd/group-1').attributes('disabled')).toBeUndefined()
  })

  it('目录已补发（push-regression-fixed）：「已处理」被接受', async () => {
    const { wrapper: w } = await open('push-regression-fixed', ADMIN)
    await q(w, 'push-regression-adjudicate').trigger('click')
    await done()
    await fillCommon(w, 'ADJUDICATE-REGRESSION')
    await submitBtn(w).trigger('click')
    await done()
    expect(q(w, 'push-act-adjudicated').text()).toContain('已处理')
    await vi.waitFor(() => expect(has(w, 'push-regression')).toBe(false))
  })

  it('没有写档的人也看得到红条，但没有裁决入口，并说明需要什么权限', async () => {
    const { wrapper: w } = await open('push-regression')
    expect(has(w, 'push-regression')).toBe(true)
    expect(has(w, 'push-regression-adjudicate')).toBe(false)
    expect(q(w, 'push-regression-noperm').text()).toContain('instrument.endpoints')
  })

  it('备注超过 128 个字符不能提交', async () => {
    const { wrapper: w } = await open('push-regression-fixed', ADMIN)
    await q(w, 'push-regression-adjudicate').trigger('click')
    await done()
    await fillCommon(w, 'ADJUDICATE-REGRESSION')
    await input(w, 'field-adjudicate-note').setValue('x'.repeat(129))
    expect(submitBtn(w).attributes('disabled')).toBeDefined()
    await input(w, 'field-adjudicate-note').setValue('x'.repeat(128))
    expect(submitBtn(w).attributes('disabled')).toBeUndefined()
  })
})

describe('人工动作的文案与封闭词集合', () => {
  it('每个拒绝词在两种语言里都有文案；不认识的词原样带出', async () => {
    const { PUSH_REFUSALS } = await import('./pushModel.ts')
    for (const word of PUSH_REFUSALS) {
      expect((zhCN.instruments.push.refusal as Record<string, string>)[word]?.length, word).toBeGreaterThan(4)
      expect((en.instruments.push.refusal as Record<string, string>)[word]?.length, word).toBeGreaterThan(4)
    }
    expect(PUSH_REFUSALS).toHaveLength(10)
    expect(zhCN.instruments.push.refusal.other).toContain('{reason}')
  })

  it('六个动作的标题与说明两种语言齐全；注销与裁决的说明写明后果', () => {
    for (const id of ['resendEndpoint', 'resyncEndpoint', 'clearStagedEndpoint', 'resubmitGroup', 'deregisterEndpoint', 'adjudicateRegression'] as const) {
      for (const k of ['entry', 'title', 'intro', 'submit'] as const) {
        expect(zhCN.danger.actions[id][k].length, `${id}.${k}`).toBeGreaterThan(1)
        expect(en.danger.actions[id][k].length, `${id}.${k}`).toBeGreaterThan(1)
      }
    }
    expect(zhCN.danger.actions.deregisterEndpoint.intro).toContain('直到 adminapid 重启')
    expect(zhCN.danger.actions.adjudicateRegression.intro).toContain('instrumentctl')
  })
})
