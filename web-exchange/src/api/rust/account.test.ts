import { it, expect, vi, afterEach } from 'vitest'
import { transferStatus } from './account'

afterEach(() => vi.unstubAllGlobals())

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
  expect(fetcher).toHaveBeenCalledWith('/api/pri/v1/history/transfers?page=1', expect.not.objectContaining({ method: 'POST' }))
})
vi.hoisted(() => {
  vi.stubEnv('VITE_BACKEND', 'rust')
})
import { rust } from './http'
it('runs with Rust endpoints enabled', () => expect(rust).toBe(true))
