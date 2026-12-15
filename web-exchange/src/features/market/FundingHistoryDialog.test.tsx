// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { ApiError } from '../../api/client'
import type { FetchFundingHistory, FundingHistoryPage, FundingRound } from '../../api/market'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { TooltipProvider } from '../../shared/ui'
import { formatCoverage, FundingHistoryDialog } from './FundingHistoryDialog'

const DAY = 86_400_000_000_000n
const NOW = 1_793_500_000n * 1_000_000_000n
const r = (id: bigint, rate: bigint, over: Partial<FundingRound> = {}): FundingRound => ({ roundId: id, settledRate: { value: rate, scale: 8 }, settledAtNs: NOW - (10n - id) * DAY, coverage: 1000n, degraded: false, unpriced: false, fallback: false, ...over })
const page = (rounds: FundingRound[], over: Partial<FundingHistoryPage> = {}): FundingHistoryPage => ({ rounds, nextCursor: null, retainedFromNs: NOW - 100n * DAY, loggedThroughNs: NOW, ...over })
const env = (code: number, status: number) => new ApiError(status, { errCode: code, errMsg: '服务端原文', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, String(code))

beforeEach(() => resetCapabilitiesForTest())
afterEach(cleanup)

const show = (f: FetchFundingHistory) => render(<TooltipProvider><FundingHistoryDialog symbol="BTC_USDT" open onOpenChange={() => undefined} fetchPage={f} /></TooltipProvider>)
const one = (rounds: FundingRound[], over: Partial<FundingHistoryPage> = {}): FetchFundingHistory => async () => page(rounds, over)

describe('FundingHistoryDialog', () => {
  it('lists settled rounds newest first with the rate as a signed percentage, coverage and notes', async () => {
    show(one([r(7n, 10_000n), r(8n, -12_000n, { coverage: 640n, degraded: true }), r(9n, 0n, { unpriced: true, fallback: true })]))
    const table = await screen.findByRole('table', { name: 'Funding rate history' })
    const rows = within(table).getAllByRole('row').slice(1)
    expect(rows).toHaveLength(3)
    expect(rows[0]!.textContent).toContain('0.0000%') // 第 9 轮最新，在最前
    expect(rows[1]!.textContent).toContain('-0.0120%')
    expect(rows[1]!.textContent).toContain('64.0%')
    expect(rows[2]!.textContent).toContain('0.0100%')
    expect(within(table).getByText('-0.0120%').className).toContain('down')
    expect(within(table).getByText('0.0100%').className).toContain('up')
    expect(screen.getByText('Degraded')).toBeTruthy()
    expect(screen.getByText('No settlement price')).toBeTruthy()
    expect(screen.getByText('Book fallback')).toBeTruthy()
    expect(screen.getByRole('dialog').textContent).toContain('BTC/USDT funding rate history')
  })

  it('opens field help and returns to the same history when dismissed', async () => {
    show(one([r(9n, 10_000n)]))
    const table = await screen.findByRole('table', { name: 'Funding rate history' })
    const trigger = screen.getByRole('button', { name: 'How to read funding rate history' })
    expect(screen.queryByRole('dialog', { name: 'How to read funding rate history' })).toBeNull()
    trigger.focus()
    fireEvent.click(trigger)

    const help = screen.getByRole('dialog', { name: 'How to read funding rate history' })
    for (const label of ['Rate', 'Coverage', 'Notes', 'Degraded', 'No settlement price', 'Book fallback']) {
      expect(within(help).getByText(label)).toBeTruthy()
    }
    expect(help.textContent).toContain('0.01%')
    expect(help.textContent).toContain('0.0%')

    fireEvent.keyDown(help, { key: 'Escape' })
    await waitFor(() => expect(document.activeElement).toBe(trigger))
    expect(screen.queryByRole('dialog', { name: 'How to read funding rate history' })).toBeNull()
    expect(screen.getByRole('table', { name: 'Funding rate history' })).toBe(table)
  })

  it('coverage is shown as a percentage with one decimal from the per-mille value', () => {
    expect(formatCoverage(1000n)).toBe('100.0%')
    expect(formatCoverage(995n)).toBe('99.5%')
    expect(formatCoverage(0n)).toBe('0.0%')
  })

  it('without history it says so', async () => {
    show(one([], { loggedThroughNs: 0n, retainedFromNs: 0n }))
    expect(await screen.findByText('No settled rounds yet')).toBeTruthy()
  })

  it('on a gateway without the endpoint (404/1017) it says it is not available here — calm text, no server text, no alert', async () => {
    show(async () => { throw env(1017, 404) })
    expect(await screen.findByText('Funding rate history is not available in this environment')).toBeTruthy()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(document.body.textContent).not.toContain('服务端原文')
  })

  it('a failure shows site copy, never the server text', async () => {
    show(async () => { throw env(1004, 422) })
    expect(await screen.findByText('Could not load the funding rate history; retrying shortly')).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
  })

  it('"Load earlier" loads the previous window and ends with "No earlier records"', async () => {
    let calls = 0
    show(async (_s, q) => {
      calls++
      if (q?.limit === 1) return page([], { retainedFromNs: NOW - 40n * DAY })
      return calls === 2 ? page([r(9n, 10_000n)], { retainedFromNs: NOW - 40n * DAY }) : page([r(1n, 20_000n)], { retainedFromNs: NOW - 40n * DAY })
    })
    const btn = await screen.findByRole('button', { name: 'Load earlier' })
    fireEvent.click(btn)
    await waitFor(() => expect(screen.getByText('No earlier records')).toBeTruthy())
    expect(within(screen.getByRole('table')).getAllByRole('row')).toHaveLength(3)
  })

  it('a failed "load earlier" says so and the button stays', async () => {
    let n = 0
    show(async (_s, q) => {
      n++
      if (q?.limit === 1 || n === 2) return page([r(9n, 10_000n)])
      throw env(9003, 503)
    })
    fireEvent.click(await screen.findByRole('button', { name: 'Load earlier' }))
    expect(await screen.findByText('Could not load earlier records; try again')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Load earlier' })).toBeTruthy()
  })

  it('nothing is fetched while the dialog is closed', () => {
    let calls = 0
    render(<TooltipProvider><FundingHistoryDialog symbol="BTC_USDT" open={false} onOpenChange={() => undefined} fetchPage={async () => { calls++; return page([]) }} /></TooltipProvider>)
    expect(calls).toBe(0)
  })
})

it('reloads an open history on settlement, without refetching every heartbeat', async () => {
  let reads = 0
  const fetchPage: FetchFundingHistory = async () => {
    reads++
    return page([r(9n, 10000n)])
  }
  const dialog = (settledAtNs: bigint) => (
    <TooltipProvider>
      <FundingHistoryDialog symbol="BTC_USDT" open onOpenChange={() => undefined} fetchPage={fetchPage} settledAtNs={settledAtNs} />
    </TooltipProvider>
  )
  const { rerender } = render(dialog(10n))
  await screen.findByRole('table')
  expect(reads).toBe(2)
  rerender(dialog(10n))
  expect(reads).toBe(2)
  rerender(dialog(11n))
  await screen.findByRole('table')
  expect(reads).toBe(4)
})
