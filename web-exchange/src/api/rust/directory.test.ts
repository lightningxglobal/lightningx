import { afterEach, expect, it, vi } from 'vitest'
import { listSubaccounts } from '../subaccounts'
import { revokeApiKey } from '../apikeys'
import { listTestCoins, requestTestCoins } from '../testcoins'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
afterEach(() => vi.unstubAllGlobals())

it('uses private account routes and preserves large trading IDs', async () => {
  const calls: string[] = []
  vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
    calls.push((init.method ?? 'GET') + ' ' + path)
    expect(new Headers(init.headers).get('authorization')).toBe('Bearer jwt')
    return Response.json({ accounts: [{ account_id: '4503599627370497', is_main: false }] })
  })
  expect((await listSubaccounts('jwt'))[0]?.id).toBe('4503599627370497')
  await revokeApiKey('jwt', 'key')
  expect(calls).toEqual(['GET /api/pri/v1/subaccounts', 'DELETE /api/pri/v1/api-keys?key_id=key'])
})

it('passes test-credit idempotency and displays the server cooldown', async () => {
  vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
    expect(path).toBe('/api/pri/v1/test-coins')
    if (!init.method) return Response.json({ requests: [] })
    expect(new Headers(init.headers).get('idempotency-key')).toBe('claim')
    return Response.json({ retry_after_ms: 3210 }, { status: 429 })
  })
  expect(await listTestCoins('jwt')).toEqual([])
  await expect(requestTestCoins('jwt','claim')).rejects.toMatchObject({
    status: 429, envelope: { errCode: 3014, retryAfterMs: 3210n },
  })
})
