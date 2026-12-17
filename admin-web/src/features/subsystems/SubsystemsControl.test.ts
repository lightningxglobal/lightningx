import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
})

async function open(role: string) {
  sessionStorage.clear()
  resetUnresolved()
  const m = await mountApp('/subsystems', { token: `mock:${role}` })
  await vi.waitFor(() => expect(has(m.wrapper, 'ctl-gatewayd')).toBe(true))
  await flushPromises()
  return m
}
async function run(w: W, button: string, id: string) {
  await q(w, button).trigger('click')
  await w.get('[data-testid="field-ref"] input').setValue('OPS-1')
  await w.get('[data-testid="field-reason"] textarea').setValue('维护窗口')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(id)
  await w.get('[data-testid="danger-submit"]').trigger('click')
}

describe('子系统进程控制（暂停／继续进程工作线程）', () => {
  it('主路径：暂停交易网关 → 已暂停；继续 → 运行中；页内写明这不是交易暂停', async () => {
    const { wrapper: w } = await open('super-admin')
    expect(q(w, 'ctl-not-trading').text()).toContain('这不是交易暂停')
    expect(q(w, 'ctl-state-gatewayd').text()).toContain('运行中')
    await run(w, 'ctl-pause-gatewayd', 'gatewayd')
    await vi.waitFor(() => expect(has(w, 'ctl-receipt-ok')).toBe(true))
    await w.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(() => expect(q(w, 'ctl-state-gatewayd').text()).toContain('已暂停'))
    expect(q(w, 'ctl-last-gatewayd').text()).toContain('暂停')
    expect(q(w, 'ctl-last-gatewayd').text()).toContain('成功')
    await run(w, 'ctl-resume-gatewayd', 'gatewayd')
    await vi.waitFor(() => expect(has(w, 'ctl-receipt-ok')).toBe(true))
    await w.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(() => expect(q(w, 'ctl-state-gatewayd').text()).toContain('运行中'))
  })

  it('键入的不是子系统编号时不能提交', async () => {
    const { wrapper: w } = await open('super-admin')
    await q(w, 'ctl-pause-gatewayd').trigger('click')
    await w.get('[data-testid="field-ref"] input').setValue('OPS-1')
    await w.get('[data-testid="field-reason"] textarea').setValue('维护窗口')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('pubgatewayd')
    expect(w.get('[data-testid="danger-submit"]').attributes('disabled')).toBeDefined()
  })

  it('权限：只持 subsystem.pause 看不到继续；只持 subsystem.resume 看不到暂停', async () => {
    const a = await open('emergency-stopper')
    expect(has(a.wrapper, 'ctl-pause-gatewayd')).toBe(true)
    expect(has(a.wrapper, 'ctl-resume-gatewayd')).toBe(false)
    document.body.innerHTML = ''
    const b = await open('resumer')
    expect(has(b.wrapper, 'ctl-pause-gatewayd')).toBe(false)
    expect(has(b.wrapper, 'ctl-resume-gatewayd')).toBe(true)
  })

  it('子系统暂不支持（501）：具名文案，不是错误态', async () => {
    const { wrapper: w } = await open('super-admin')
    await run(w, 'ctl-pause-mdsd', 'mdsd')
    await vi.waitFor(() => expect(has(w, 'ctl-receipt-not-supported')).toBe(true))
    expect(q(w, 'ctl-receipt-not-supported').text()).toContain('暂不支持暂停／继续（子系统侧尚未实现）')
    expect(has(w, 'result-unexpected')).toBe(false)
    await w.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(() => expect(has(w, 'ctl-notsupported-mdsd')).toBe(true))
    expect(q(w, 'ctl-state-mdsd').text()).toContain('状态未知')
  })

  it('结果未知（9001）：写状态未知；同键重放收口', async () => {
    const { wrapper: w } = await open('super-admin')
    await run(w, 'ctl-pause-accountd', 'accountd')
    await vi.waitFor(() => expect(has(w, 'result-subsystem_unknown')).toBe(true))
    expect(q(w, 'result-subsystem_unknown').text()).toContain('状态未知')
    expect(q(w, 'result-subsystem_unknown').text()).toContain('同一个键')
    await w.get('[data-testid="danger-close"]').trigger('click')
    await q(w, 'ctl-pause-accountd').trigger('click')
    await w.get('[data-testid="field-ref"] input').setValue('OPS-1')
    expect(has(w, 'danger-blocked')).toBe(true)
    await w.get('[data-testid="danger-replay"]').trigger('click')
    await vi.waitFor(() => expect(has(w, 'ctl-receipt-ok')).toBe(true))
    await w.get('[data-testid="danger-close"]').trigger('click')
    await vi.waitFor(() => expect(q(w, 'ctl-state-accountd').text()).toContain('已暂停'))
  })

  it('撮合集群、前置风控集群是只读项：显示健康与只读标注，没有暂停／继续按钮', async () => {
    const { wrapper: w } = await open('super-admin')
    for (const id of ['matcherd', 'riskd']) {
      expect(q(w, `ctl-readonly-${id}`).text()).toContain('只读（复制状态，控制需走定序）')
      expect(has(w, `health-${id}`)).toBe(true)
      expect(has(w, `ctl-pause-${id}`)).toBe(false)
      expect(has(w, `ctl-resume-${id}`)).toBe(false)
    }
    expect(q(w, 'replicated-risk').text()).toContain('暂不支持')
  })
})
