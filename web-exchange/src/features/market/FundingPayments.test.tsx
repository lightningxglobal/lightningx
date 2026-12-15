// @vitest-environment jsdom
import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { TooltipProvider } from '../../shared/ui'
import { FundingHistoryDialog } from './FundingHistoryDialog'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
const session = vi.hoisted(() => ({ token: '' }))
vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ session }) }))

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

it('only fetches private payments for a signed-in user while the dialog is open', async () => {
  const get = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async () => Response.json({
    items: [{ settled_at: '2026-10-02T00:00:00Z', amount_atoms: '-123456789' }],
  }))
  vi.stubGlobal('fetch', get)
  const fetchPage = async () => ({ rounds: [], retainedFromNs: 0n, loggedThroughNs: 0n, nextCursor: null })
  const show = (open: boolean, settledAtNs = 1n) => (
    <TooltipProvider><FundingHistoryDialog symbol="BTC_PERP" settledAtNs={settledAtNs} open={open} onOpenChange={() => undefined} fetchPage={fetchPage} /></TooltipProvider>
  )
  const { rerender } = render(show(true))
  expect(get).not.toHaveBeenCalled()
  session.token = 'test-token'
  rerender(show(false))
  expect(get).not.toHaveBeenCalled()
  rerender(show(true))
  await screen.findByText('-1.23456789')
  expect(get).toHaveBeenCalledTimes(1)
  expect(screen.getByText('My latest payments (USDT)')).toBeTruthy()
  rerender(show(true, 2n))
  await screen.findByText('-1.23456789')
  expect(get).toHaveBeenCalledTimes(2)
  expect(screen.getAllByRole('table')).toHaveLength(1)
  const [url, init] = get.mock.calls[0]!
  expect(url).toBe('/api/pri/v1/history/funding-payments?symbol=BTC_PERP&page=1&page_size=5')
  expect(new Headers(init.headers).get('Authorization')).toBe('Bearer test-token')
})
