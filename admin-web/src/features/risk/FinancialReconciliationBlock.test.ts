import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ApiError } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { FinancialReconciliationDifferences, FinancialReconciliationResponse, ListFinancialReconciliationDifferencesQuery } from '../../api/generated/adminApi.ts'
import { mountApp } from '../../test-utils.ts'

const TOKEN = 'mock:super-admin'
const report: NonNullable<FinancialReconciliationResponse['latest']> = {
  id: 'report-a', started_at: '2026-12-06T02:00:00Z', finished_at: '2026-12-06T02:00:01Z',
  complete: false, funds_status: 'difference', positions_status: 'incomparable', positions_by_account_status: 'unverified',
  funds_checked_groups: '1', positions_checked_groups: '1', total_differences: '2', retained_differences: '1',
  groups: [{
    group: '1', funds: { status: 'difference', comparable: true, baseline_seq: '42', projection_seq: '42' },
    positions: { status: 'observed', group_seq: '56', accounts: '2' },
  }, {
    group: '2', funds: { status: 'incomparable', comparable: false, reason: 'ledger_watermark_mismatch', baseline_seq: '41', projection_seq: '40' },
    positions: { status: 'unverified', accounts: '0' },
  }],
  fund_totals: [{ asset: '3', code: 'USDT', scale: '6', accounts: '2', keys: '2',
    confirmed: { rows: '2', net: '0', absolute: '2' }, observed: { rows: '0', net: '0', absolute: '0' } }],
  position_totals: [{ instrument: '5', net: '9007199254740993', nonzero_accounts: '1' }],
}

afterEach(() => {
  localStorage.clear()
  sessionStorage.clear()
  history.replaceState({}, '', '/')
})

describe('全量对账报告', () => {
  it('授权角色可直接打开报告，保留精度、水位、UTC 和逐户未核验状态', async () => {
    const base = createMockApi(() => TOKEN)
    const riskFund = vi.fn(base.riskFund)
    const getFinancialReconciliation = vi.fn(async (): Promise<FinancialReconciliationResponse> => ({
      status: 'finished', latest: report, last_complete: null,
    }))
    const listFinancialReconciliationDifferences = vi.fn(async (id: string) => ({ report: id, rows: [{
      group: '1', check: 'C5', account: '9007199254740993', asset: '3', bucket: '4',
      status: 'confirmed', baseline: '9', projection: '10', delta: '1',
    }] }))
    const app = await mountApp('/risk', { token: TOKEN, api: {
      ...base, riskFund, getFinancialReconciliation, listFinancialReconciliationDifferences,
      whoami: async () => ({
        ...await base.whoami(),
        permissions: ['state.read', 'reconcile.read'],
        features: [{ id: 'base', tier: 'read' as const }, { id: 'reconcile.view', tier: 'read' as const }],
      }),
    } })
    try {
      await vi.waitFor(() => expect(app.wrapper.find('[data-testid="financial-report"]').exists()).toBe(true))
      const section = app.wrapper.get('[data-testid="financial-report"]')
      expect(section.text()).toContain('UTC')
      expect(section.text()).toContain('不可比较')
      expect(section.text()).toContain('未核验')
      expect(section.text()).toContain('0.000002')
      expect(section.text()).toContain('9007199254740993')
      expect(section.get('[data-testid="financial-group-2"]').text()).toContain('41 / 40')
      expect(riskFund).not.toHaveBeenCalled()
      await section.get('[data-testid="financial-open-differences"]').trigger('click')
      await vi.waitFor(() => expect(app.wrapper.find('[data-testid="financial-differences"]').exists()).toBe(true))
      expect(listFinancialReconciliationDifferences.mock.calls[0]?.[0]).toBe('report-a')
      expect(app.wrapper.get('[data-testid="financial-differences"]').text()).toContain('9007199254740993')
    } finally {
      app.wrapper.unmount()
    }
  })

  it('普通风控读者只加载既有风控数据', async () => {
    const token = 'mock:risk-reader'
    const base = createMockApi(() => token)
    const getFinancialReconciliation = vi.fn()
    const app = await mountApp('/risk', { token, api: { ...base, getFinancialReconciliation } })
    try {
      await vi.waitFor(() => expect(app.wrapper.find('[data-testid="risk-page"]').exists()).toBe(true))
      expect(app.wrapper.find('[data-testid="financial-reconciliation"]').exists()).toBe(false)
      expect(getFinancialReconciliation).not.toHaveBeenCalled()
    } finally {
      app.wrapper.unmount()
    }
  })
})

it('固定已应用筛选并可切换上一份完整报告，过期时保留报告选择', async () => {
  const base = createMockApi(() => TOKEN)
  const complete = { ...report, id: 'report-complete', complete: true,
    groups: [{ ...report.groups[0]!, funds: { ...report.groups[0]!.funds, totals: report.fund_totals } }] }
  const listFinancialReconciliationDifferences = vi.fn(async (id: string, query?: ListFinancialReconciliationDifferencesQuery) => {
    if (query?.cursor) throw new ApiError({ status: 404, errCode: 1017, errMsg: '', retry: 'never', retryAfterMs: '0', requestId: '', reason: 'not_found' })
    return { report: id, rows: [], next: id + '.1' }
  })
  const app = await mountApp('/risk', { token: TOKEN, api: {
    ...base,
    getFinancialReconciliation: async () => ({ status: 'finished', latest: report, last_complete: complete }),
    listFinancialReconciliationDifferences,
  } })
  try {
    const w = app.wrapper
    await vi.waitFor(() => expect(w.find('[data-testid="financial-view-complete"]').exists()).toBe(true))
    await w.get('[data-testid="financial-view-complete"]').trigger('click')
    expect(w.get('[data-testid="financial-group-1"]').text()).toContain('2 · 0.000000 / 0.000002')
    await w.get('[data-testid="financial-open-differences"]').trigger('click')
    await vi.waitFor(() => expect(w.find('[data-testid="financial-more"]').exists()).toBe(true))
    await w.get('[data-testid="financial-differences"] input').setValue('2')
    await w.get('[data-testid="financial-more"]').trigger('click')
    await vi.waitFor(() => expect(w.get('[data-testid="financial-differences"]').text()).toContain('这份报告已过期'))
    expect(listFinancialReconciliationDifferences.mock.calls.map(([id, query]) => [id, query?.group, query?.cursor])).toEqual([
      ['report-complete', '', undefined],
      ['report-complete', '', 'report-complete.1'],
    ])
    await w.get('[data-testid="financial-view-latest"]').trigger('click')
    await w.get('[data-testid="financial-open-differences"]').trigger('click')
    expect(listFinancialReconciliationDifferences.mock.calls[2]?.[0]).toBe('report-a')
  } finally {
    app.wrapper.unmount()
  }
})

it('切换报告后忽略上一份报告迟到的明细', async () => {
  const base = createMockApi(() => TOKEN)
  const complete = { ...report, id: 'prior', complete: true }
  let finishPrior!: (response: FinancialReconciliationDifferences) => void
  const prior = new Promise<FinancialReconciliationDifferences>((resolve) => { finishPrior = resolve })
  const row = { group: '1', check: 'C5', account: 'late-row', asset: '3', bucket: '4',
    status: 'confirmed', baseline: '9', projection: '10', delta: '1' }
  const app = await mountApp('/risk', { token: TOKEN, api: {
    ...base,
    getFinancialReconciliation: async () => ({ status: 'finished', latest: report, last_complete: complete }),
    listFinancialReconciliationDifferences: async (id: string) =>
      id === 'prior' ? prior : { report: id, rows: [{ ...row, account: 'current-row' }] },
  } })
  try {
    const w = app.wrapper
    await vi.waitFor(() => expect(w.find('[data-testid="financial-view-complete"]').exists()).toBe(true))
    await w.get('[data-testid="financial-view-complete"]').trigger('click')
    await w.get('[data-testid="financial-open-differences"]').trigger('click')
    await w.get('[data-testid="financial-view-latest"]').trigger('click')
    await w.get('[data-testid="financial-open-differences"]').trigger('click')
    await vi.waitFor(() => expect(w.get('[data-testid="financial-differences"]').text()).toContain('current-row'))
    finishPrior({ report: 'prior', rows: [row] })
    await flushPromises()
    expect(w.get('[data-testid="financial-differences"]').text()).not.toContain('late-row')
  } finally {
    finishPrior({ report: 'prior', rows: [] })
    app.wrapper.unmount()
  }
})
