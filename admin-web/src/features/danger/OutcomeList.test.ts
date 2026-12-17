import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createAppI18n } from '../../shared/i18n/index.ts'
import OutcomeList from './OutcomeList.vue'
import type { OutcomeRow } from './outcome.ts'

const row = (group: string, outcome: OutcomeRow['outcome'], o: Partial<OutcomeRow> = {}): OutcomeRow => ({
  group,
  intentId: `adm-1-g${group}`,
  outcome,
  reason: '',
  attempts: '1',
  channels: { fast: outcome, slow: 'na' },
  late: '',
  ...o,
})
const make = (rows: OutcomeRow[], props: Record<string, unknown> = {}) => mount(OutcomeList, { props: { rows, ...props }, global: { plugins: [createAppI18n()] } })

describe('OutcomeList', () => {
  it('全部 applied 才写「全部确认」', () => {
    const w = make([row('1', 'applied'), row('2', 'applied')])
    expect(w.get('[data-testid="outcome-headline"]').text()).toContain('全部确认')
    expect(w.get('[data-testid="danger-outcome"]').attributes('data-kind')).toBe('all_applied')
  })

  it('部分 pending 不是全部确认：写「部分生效，后台仍在重发」，且是 assertive 告警', () => {
    const w = make([row('1', 'applied'), row('2', 'pending', { reason: 'timeout', attempts: '3' })])
    expect(w.text()).not.toContain('全部确认')
    const a = w.get('[data-testid="partial-alert"]')
    expect(a.text()).toContain('部分生效，后台仍在重发')
    expect(a.attributes('role')).toBe('alert')
    expect(w.find('[data-testid="outcome-headline"]').exists()).toBe(false)
  })

  it('全不可达（全部 pending）：写待生效，后台重发中；reason=not_sent 原样显示，不翻成「未发出」', () => {
    const w = make([row('1', 'pending', { reason: 'not_connected' }), row('2', 'pending', { reason: 'not_sent' })])
    expect(w.text()).toContain('待生效，后台重发中')
    expect(w.text()).not.toContain('未发出')
    expect(w.text()).not.toContain('全部确认')
    expect(w.text()).toContain('not_sent')
  })

  it('逐组显示结果（图标＋文字）、reason、attempts；五种结果各有文字', () => {
    const w = make([row('1', 'applied'), row('2', 'pending', { reason: 'timeout', attempts: '3' }), row('3', 'failed', { reason: 'risk_rejected_47' }), row('4', 'superseded'), row('5', 'cancelled')])
    const cell = (g: string) => w.get(`[data-testid="outcome-${g}"]`).text()
    expect(cell('1')).toBe('✓已生效')
    expect(cell('2')).toBe('⏱待生效')
    expect(cell('3')).toBe('✕失败')
    expect(cell('4')).toBe('↷已被取代')
    expect(cell('5')).toBe('⊘已取消')
    expect(w.text()).toContain('timeout')
    expect(w.text()).toContain('risk_rejected_47')
    expect(w.text()).toContain('各组结果不一致')
  })

  it('late：红色人工核对告警（role=alert）；带 late 的 applied 不算全部确认', () => {
    const w = make([row('1', 'applied', { late: 'late_applied' })])
    const a = w.get('[data-testid="late-alert"]')
    expect(a.attributes('role')).toBe('alert')
    expect(a.text()).toContain('迟到结果')
    expect(a.text()).toContain('adm-1-g1')
    expect(w.text()).not.toContain('全部确认')
    expect(w.get('[data-testid="outcome-headline"]').text()).toContain('需人工核对')
  })

  it('通道列：slow 恒不适用并隐藏；slow 启用时才出现', () => {
    const w1 = make([row('1', 'applied')])
    expect(w1.text()).not.toContain('通道')
    const w2 = make([row('1', 'failed', { channels: { fast: 'failed', slow: 'pending' } })])
    expect(w2.text()).toContain('通道')
    expect(w2.text()).toContain('快路：失败；慢路：待生效')
    // 快路失败、慢路已入队＝综合待生效
    expect(w2.get('[data-testid="danger-outcome"]').attributes('data-kind')).toBe('all_pending')
  })

  it('pending 行的「取消该意图」按功能档位显隐，点击发出意图号', async () => {
    const rows = [row('1', 'applied'), row('2', 'pending')]
    expect(make(rows).find('[data-testid="cancel-intent-adm-1-g2"]').exists()).toBe(false)
    const w = make(rows, { canCancel: true })
    expect(w.find('[data-testid="cancel-intent-adm-1-g1"]').exists()).toBe(false) // applied 的不能取消
    await w.get('[data-testid="cancel-intent-adm-1-g2"]').trigger('click')
    expect(w.emitted('cancel')).toEqual([['adm-1-g2']])
  })
})
