import { afterEach, expect, it, vi } from 'vitest'
import { confirmEmailVerify, confirmPasswordReset, requestPasswordReset, sendEmailVerifyCode } from '../auth'
import { logout } from '../client'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
afterEach(() => vi.unstubAllGlobals())

it('routes verification, recovery and logout through the private gateway', async () => {
  const calls: [string, string | null][] = []
  vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
    calls.push([path, new Headers(init.headers).get('authorization')])
    return path.endsWith('/logout') ? new Response(null, { status: 204 }) : Response.json({})
  })
  await sendEmailVerifyCode('jwt')
  await confirmEmailVerify('jwt', '012345')
  await requestPasswordReset('test@example.invalid')
  await confirmPasswordReset('x', 'password')
  await logout('jwt')
  expect(calls).toEqual([
    ['/api/pri/v1/auth/email/verify/send', 'Bearer jwt'],
    ['/api/pri/v1/auth/email/verify/confirm', 'Bearer jwt'],
    ['/api/pri/v1/auth/password/reset/request', null],
    ['/api/pri/v1/auth/password/reset/confirm', null],
    ['/api/pri/v1/auth/logout', 'Bearer jwt'],
  ])
})

it('uses device IDs and submits the second factor on session revocation', async () => {
  const { listDeviceSessions, revokeDeviceSession } = await import('../devices')
  const id = 'a'.repeat(32)
  const fetcher = vi.fn(async () => Response.json({ sessions: [{ device_id: id, summary: 'Chrome' }] }))
  vi.stubGlobal('fetch', fetcher)
  expect((await listDeviceSessions('jwt'))[0]).toMatchObject({ id, device: 'Chrome' })
  await revokeDeviceSession('jwt', id, { password: 'proof', totp: '012345' })
  expect(fetcher).toHaveBeenLastCalledWith('/api/pri/v1/auth/sessions/revoke', expect.objectContaining({
    body: JSON.stringify({ password: 'proof', totp: '012345', device_id: id }),
  }))
})
