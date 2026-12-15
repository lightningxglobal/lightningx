// @vitest-environment jsdom
import { cleanup, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { RiskBar, formatRatio, marginUsed, ratioPercent, riskLevel } from './RiskBar'
import { BTC, UNAVAILABLE, balanceView, bareData, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'
import type { BalanceView } from '../../api/accountRead'

afterEach(cleanup)

const assetWire = (reserved: string, positionMargin = '0.000000') => ({
  asset: 'USDT', asset_id: 3, total: '1000.000000', equity: '1000.000000',
  funding: { available: '0.000000', restricted: '0.000000', total: '0.000000' },
  trading: { wallet_balance: '1000.000000', reserved, position_margin: positionMargin, frozen: reserved, available: '900.000000', debt: '0.000000', risk_state: 'healthy' },
})

const withRisk = (patch: Record<string, unknown>, head: Record<string, unknown> = {}) =>
  tradeData({ balance: remote(balanceView((w) => { Object.assign((w['risk'] as Record<string, unknown>[])[0] as Record<string, unknown>, patch); Object.assign(w, head) })) })

describe('RiskBar', () => {
  it('shows equity, available, margin used, PnL and the margin ratio', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({}, { assets: [assetWire('100.000000')] }))
    const grid = screen.getByText('Equity').closest('dl') as HTMLElement
    expect(grid.textContent).toContain('1,000.00')
    expect(grid.textContent).toContain('249.00')
    expect(grid.textContent).toContain('751.00') // 持仓初始保证金 651 + 挂单占用 100
    expect(screen.getByTestId('risk-used-split').textContent).toBe('Positions 651.00 · Open orders 100.00')
    expect(grid.textContent).toContain('+100.00') // 盈亏带正负号
    expect(screen.getByText('32.55%')).toBeTruthy()
    expect(screen.getByRole('progressbar', { name: 'Margin ratio' }).getAttribute('value')).toBe('32')
  })

  it('goes yellow, then red, as the ratio climbs; the tag says it in words, not only colour', () => {
    const { unmount } = renderTrade(<RiskBar sym={BTC} />, withRisk({ margin_ratio: '0.6000' }))
    expect(screen.getByTestId('risk-slot').className).toContain('trade-risk-warn')
    expect(screen.getByText('Elevated')).toBeTruthy()
    unmount()
    renderTrade(<RiskBar sym={BTC} />, withRisk({ margin_ratio: '0.8500' }))
    expect(screen.getByTestId('risk-slot').className).toContain('trade-risk-danger')
    expect(screen.getByText('High risk')).toBeTruthy()
  })

  it('a liquidation in progress is loud, and a ratio above 100% never overflows the bar', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ risk_state: 'liquidate', margin_ratio: '9999.9999' }, { liquidating: true }))
    expect(screen.getByText('Your account is being liquidated.')).toBeTruthy()
    expect(screen.getByRole('progressbar', { name: 'Margin ratio' }).getAttribute('value')).toBe('100')
  })

  it('an unknown risk state (no mark price) is explained and shows no ratio', () => {
    const d = withRisk({ risk_state: 'unknown' })
    ;((d.balance.data as BalanceView).risk[0] as { marginRatio: null }).marginRatio = null
    renderTrade(<RiskBar sym={BTC} />, d)
    expect(screen.getByText(/mark price is missing/)).toBeTruthy()
    expect(screen.getByText('Margin ratio').nextElementSibling?.textContent).toBe('—')
  })

  it('stale data is labelled', () => {
    renderTrade(<RiskBar sym={BTC} />, tradeData({ balance: remote(balanceView((w) => { w['stale'] = true })) }))
    expect(screen.getByText('Data not updating')).toBeTruthy()
  })

  it('without the account endpoints keeps its layout, shows dashes and says why (section 7.4)', () => {
    renderTrade(<RiskBar sym={BTC} />, bareData())
    expect(screen.getByText('Account data is not enabled in this environment, so it cannot be shown.')).toBeTruthy()
    const dashes = within4(screen.getByText('Equity').closest('dl') as HTMLElement)
    expect(dashes).toEqual(['—', '—', '—', '—'])
  })

  it('loading and error states are the shared ones', () => {
    renderTrade(<RiskBar sym={BTC} />, tradeData({ balance: remote<BalanceView>(null) }))
    expect(screen.getByTestId('risk-slot').querySelector('.ui-skeleton, [aria-busy="true"]')).not.toBeNull()
    cleanup()
    renderTrade(<RiskBar sym={BTC} />, tradeData({ balance: remote<BalanceView>(null, { kind: 'error', message: 'x', onRetry: () => undefined }) }))
    expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy()
    expect(UNAVAILABLE.kind).toBe('unavailable')
  })

  it('no risk row for the settle asset says so instead of showing zeros', () => {
    renderTrade(<RiskBar sym={BTC} />, tradeData({ balance: remote(balanceView((w) => { w['risk'] = [] })) }))
    expect(screen.getByText(/no risk data for USDT/)).toBeTruthy()
  })
})

function within4(dl: HTMLElement): string[] {
  return [...dl.querySelectorAll('dd')].map((d) => d.textContent ?? '')
}

describe('RiskBar margin used', () => {
  const used = () => (screen.getByText('Margin used').closest('div') as HTMLElement).textContent
  const split = () => screen.getByTestId('risk-used-split').textContent
  it('(a) open-order reservation only: reserved 17.04078, no position -> used 17.04078 with the orders shown', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ cross_equity: '1000000.00000', free: '999982.95922', cross_initial: '0.00000' }, { assets: [assetWire('17.04078')] }))
    expect(used()).toContain('17.04')
    expect(split()).toBe('Positions 0.00 · Open orders 17.04')
  })
  it('(b) profit is not an order reservation: position 651 + UPL +100 + reserved 0 -> used 651, orders 0 (the old equity - free version showed 751 / orders 100)', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ cross_equity: '1100.000000', cross_upl: '100.000000', free: '349.000000', cross_initial: '651.000000' }, { assets: [assetWire('0.000000')] }))
    expect(used()).toContain('651.00')
    expect(used()).not.toContain('751.00')
    expect(split()).toBe('Positions 651.00 · Open orders 0.00')
  })
  it('(c) position and reservation together add up', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ cross_initial: '651.000000' }, { assets: [assetWire('13.266000')] }))
    expect(used()).toContain('664.26')
    expect(split()).toBe('Positions 651.00 · Open orders 13.26')
  })
  it('(e) isolated 120.00 + reserved 17.04078 + no cross position -> used 137.04, split names Isolated', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ cross_initial: '0.00000' }, { assets: [assetWire('17.04078', '120.00000')] }))
    expect(used()).toContain('137.04')
    expect(split()).toBe('Positions 0.00 · Open orders 17.04 · Isolated 120.00')
  })
  it('(f) isolated 0 -> no Isolated segment', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({ cross_initial: '651.000000' }, { assets: [assetWire('0.000000', '0.000000')] }))
    expect(split()).toBe('Positions 651.00 · Open orders 0.00')
  })
  it('(d) unknown: no asset row shows a dash and no split line', () => {
    renderTrade(<RiskBar sym={BTC} />, withRisk({}, { assets: [] }))
    expect(used()).toContain('—')
    expect(screen.queryByTestId('risk-used-split')).toBeNull()
  })
  it('(d) unknown: no risk row shows a dash', () => {
    renderTrade(<RiskBar sym={BTC} />, tradeData({ balance: remote(balanceView((w) => { w['risk'] = []; w['assets'] = [assetWire('1.000000')] })) }))
    expect(screen.queryByTestId('risk-used-split')).toBeNull()
  })
  it('marginUsed aligns scales exactly and the total is the sum of the two parts', () => {
    const d = (value: bigint, scale: number) => ({ value, scale })
    const row = { crossInitial: d(65_100n, 2) } as unknown as Parameters<typeof marginUsed>[0]
    const asset = { trading: { reserved: d(1_704_078n, 5), positionMargin: d(0n, 2) } } as unknown as Parameters<typeof marginUsed>[1]
    expect(marginUsed(row, asset)).toEqual({ used: d(66_804_078n, 5), positions: d(65_100_000n, 5), orders: d(1_704_078n, 5), isolated: d(0n, 5) })
    expect(marginUsed(null, asset)).toBeNull()
    expect(marginUsed(row, null)).toBeNull()
  })
})

describe('formatRatio', () => {
  const d = (value: bigint, scale: number) => ({ value, scale })
  it('keeps exact zero, shows <0.01% for tiny positives, and 0.01% from 0.0001', () => {
    expect(formatRatio(d(0n, 4))).toBe('0.00%')
    expect(formatRatio(d(49n, 7))).toBe('<0.01%')
    expect(formatRatio(d(1n, 4))).toBe('0.01%')
    expect(formatRatio(d(3255n, 4))).toBe('32.55%')
  })
})

describe('riskLevel', () => {
  const row = (ratio: { value: bigint; scale: number } | null, riskState: 'healthy' | 'liquidate' | 'unknown' = 'healthy') =>
    ({ marginRatio: ratio, riskState }) as unknown as Parameters<typeof riskLevel>[0]
  it('is ok below 50%, warn from 50%, danger from 80%, and danger when liquidating', () => {
    expect(riskLevel(row({ value: 4999n, scale: 4 }), false)).toBe('ok')
    expect(riskLevel(row({ value: 5000n, scale: 4 }), false)).toBe('warn')
    expect(riskLevel(row({ value: 8000n, scale: 4 }), false)).toBe('danger')
    expect(riskLevel(row(null, 'liquidate'), false)).toBe('danger')
    expect(riskLevel(row(null), true)).toBe('danger')
    expect(riskLevel(null, false)).toBe('ok')
  })
  it('ratioPercent does not go through number', () => {
    expect(ratioPercent({ value: 99999999999999999n, scale: 4 })).toBe(999999999999999n)
  })
})
