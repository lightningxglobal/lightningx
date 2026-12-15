import { it, expect, vi, afterEach } from 'vitest'
import { AccountUpdates, transferStatus, snapshot } from './account'

afterEach(() => vi.unstubAllGlobals())

it('uses OMS for funds and positions, query for history and funding', async () => {
  const paths: string[] = []
  vi.stubGlobal('fetch', async (path: string) => {
    paths.push(path)
    return Response.json(path.endsWith('/positions') ? [] : { items: [], total_pages: 1 })
  })
  await snapshot('jwt', new AbortController().signal)
  expect(paths).toContain('/api/positions')
  expect(paths).toContain('/api/trading-account')
  expect(paths).toContain('/api/funding-account')
  expect(paths).toContain('/api/fills')
})
it('protects concurrent pushes without pinning old balances over later OMS reads', () => {
  const changes = new AccountUpdates()
  const funds = { equity: '10', available: '10', used_margin: '0', order_margin: '0' }
  changes.funds = { ...funds, available: '5' }
  expect(changes.merge({ funds, positions: [] }).funds.available).toBe('5')
  changes.begin()
  expect(changes.merge({ funds, positions: [] }).funds.available).toBe('10')
})
it('checks the exact transfer key on the user history, without issuing another write', async () => {
  const fetcher = vi.fn(async () =>
    Response.json({
      items: [
        { client_transfer_id: 'other', status: 'done' },
        { client_transfer_id: 'mine', status: 'rejected' },
      ],
      total_pages: 1,
    }),
  )
  vi.stubGlobal('fetch', fetcher)
  expect(await transferStatus('jwt', 'mine')).toBe('rejected')
  expect(await transferStatus('jwt', 'unknown')).toBe('pending')
  expect(fetcher).toHaveBeenCalledWith('/api/transfers?page=1', expect.not.objectContaining({ method: 'POST' }))
})
vi.hoisted(() => {
  vi.stubEnv('VITE_BACKEND', 'rust')
})
import { rust } from './http'
it('runs with Rust endpoints enabled', () => expect(rust).toBe(true))
