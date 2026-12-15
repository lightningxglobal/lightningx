// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { orderQuotaFromWire, type OrderQuota } from '../../api/quota'
import { markCapability, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { OrderQuotaLine, exhaustedWait } from './OrderQuotaLine'
import { orderQuotaWire, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'

beforeEach(() => resetCapabilitiesForTest())
afterEach(() => { cleanup(); vi.useRealTimers() })

interface Wire { tier: number; windows: Record<string, number>[] }
const quota = (patch: (w: Wire) => void = () => undefined): OrderQuota => {
  const w = orderQuotaWire() as unknown as Wire
  patch(w)
  return orderQuotaFromWire(w)
}
const exhausted = (): OrderQuota => quota((w) => { Object.assign(w.windows[0] as Record<string, number>, { used: 6, remaining: 0, reset_ms: 4200 }) })

describe('OrderQuotaLine', () => {
  it('shows both windows with what is left of each', () => {
    renderTrade(<OrderQuotaLine />)
    const line = screen.getByTestId('order-quota')
    expect(line.textContent).toContain('10 s')
    expect(line.textContent).toContain('2 / 6 left')
    expect(line.textContent).toContain('60 s')
    expect(line.textContent).toContain('96 / 100 left')
    expect(screen.queryByText(/Used up/)).toBeNull()
  })

  it('a used-up window is said in words with the wait, not only in colour', () => {
    renderTrade(<OrderQuotaLine />, tradeData({ orderQuota: remote(exhausted()) }))
    expect(screen.getByText('Used up: for about 5 s the next order or cancel will be refused.')).toBeTruthy()
  })

  it('reads again once, when the used-up window recovers: a one-off timer, not polling', () => {
    vi.useFakeTimers()
    const data = tradeData({ orderQuota: remote(exhausted()) })
    renderTrade(<OrderQuotaLine />, data)
    expect(data.orderQuota.reload).not.toHaveBeenCalled()
    act(() => { vi.advanceTimersByTime(4000) })
    expect(data.orderQuota.reload).not.toHaveBeenCalled()
    act(() => { vi.advanceTimersByTime(400) })
    expect(data.orderQuota.reload).toHaveBeenCalledTimes(1)
    act(() => { vi.advanceTimersByTime(120_000) })
    expect(data.orderQuota.reload).toHaveBeenCalledTimes(1)
  })

  it('no timer at all while nothing is used up', () => {
    vi.useFakeTimers()
    const data = tradeData()
    renderTrade(<OrderQuotaLine />, data)
    act(() => { vi.advanceTimersByTime(120_000) })
    expect(data.orderQuota.reload).not.toHaveBeenCalled()
  })

  it('an account with no tier table has no limit, and the line says so instead of showing zeros', () => {
    renderTrade(<OrderQuotaLine />, tradeData({ orderQuota: remote(orderQuotaFromWire({ tier: 0, windows: [] })) }))
    expect(screen.getByText('No order rate limit applies to this account.')).toBeTruthy()
    expect(screen.queryByText(/left/)).toBeNull()
  })

  it('a failed read is "read failed" with a manual retry — never zero, never "no limit"', () => {
    const data = tradeData({ orderQuota: remote<OrderQuota>(null, { kind: 'error', message: 'x' }) })
    renderTrade(<OrderQuotaLine />, data)
    expect(screen.getByText('Could not read the order quota.')).toBeTruthy()
    expect(screen.queryByText(/left/)).toBeNull()
    expect(screen.queryByText(/No order rate limit/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(data.orderQuota.reload).toHaveBeenCalledTimes(1)
  })

  it('a failed re-read keeps the last numbers and says the read failed', () => {
    renderTrade(<OrderQuotaLine />, tradeData({ orderQuota: remote(quota(), { kind: 'error', message: 'x' }) }))
    expect(screen.getByTestId('order-quota').textContent).toContain('2 / 6 left')
    expect(screen.getByText('Could not read the order quota.')).toBeTruthy()
  })

  it('is absent where the deployment has no such endpoint, and shows a skeleton while loading', () => {
    markCapability('order-quota', 'unavailable')
    const { container } = renderTrade(<OrderQuotaLine />, tradeData({ orderQuota: remote<OrderQuota>(null, { kind: 'unavailable' }) }))
    expect(container.querySelector('[data-testid="order-quota"]')).toBeNull()
    cleanup()
    resetCapabilitiesForTest()
    renderTrade(<OrderQuotaLine />, tradeData({ orderQuota: remote<OrderQuota>(null) }))
    expect(document.querySelector('[aria-busy="true"]')).not.toBeNull()
  })
})

describe('exhaustedWait', () => {
  it('is the latest recovery among the used-up windows, null when none is used up', () => {
    expect(exhaustedWait(quota())).toBeNull()
    expect(exhaustedWait(exhausted())).toBe(4200)
    expect(exhaustedWait(quota((w) => { w.windows.forEach((x, i) => Object.assign(x, { remaining: 0, reset_ms: i === 0 ? 4000 : 30000 })) }))).toBe(30000)
  })
})
