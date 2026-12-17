// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { GoogleButton } from './GoogleButton'
import '../../shared/i18n'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

it('keeps the browser secret out of Google and submits the signed credential to pri-gateway', async () => {
  const finish = vi.fn()
  const initialize = vi.fn()
  const renderButton = vi.fn()
  vi.stubGlobal('google', { accounts: { id: { initialize, renderButton } } })
  const requests = vi.fn(async (path: string) => Response.json(path.endsWith('/nonce')
    ? { client_id: 'test', nonce: 'nonce', browser: 'private' }
    : { token: 'session', user: { email: 'test@example.invalid' } }))
  vi.stubGlobal('fetch', requests)
  render(<GoogleButton onLogin={finish} />)
  fireEvent.click(screen.getByText('Continue with Gmail'))
  await waitFor(() => expect(renderButton).toHaveBeenCalledOnce())
  expect(initialize).toHaveBeenCalledWith({ client_id: 'test', nonce: 'nonce', callback: expect.any(Function) })
  await initialize.mock.calls[0]![0].callback({ credential: 'signed' })
  expect(requests).toHaveBeenCalledWith('/api/pri/v1/auth/google', expect.objectContaining({
    body: JSON.stringify({ credential: 'signed', browser: 'private' }),
  }))
  expect(finish).toHaveBeenCalledOnce()
})

it.each([
  [404, 'Google sign-in is not enabled here. Use your password to log in.'],
  [405, 'Google sign-in is not enabled here. Use your password to log in.'],
  [503, 'The sign-in service is temporarily unavailable. Try again later.'],
  [0, 'Could not reach the sign-in service. Check your connection and try again.'],
] as const)('explains a failed challenge (%s) before calling Google', async (status, expected) => {
  const initialize = vi.fn()
  vi.stubGlobal('google', { accounts: { id: { initialize } } })
  vi.stubGlobal('fetch', async () => {
    if (!status) throw new TypeError('Failed to fetch')
    return new Response(null, { status })
  })
  render(<GoogleButton />)
  fireEvent.click(screen.getByText('Continue with Gmail'))
  expect((await screen.findByRole('alert')).textContent).toBe(expected)
  expect(initialize).not.toHaveBeenCalled()
})

it('distinguishes a browser SDK failure from a missing route', async () => {
  vi.stubGlobal('fetch', async () => Response.json({ client_id: 'test', nonce: 'nonce', browser: 'private' }))
  vi.stubGlobal('google', { accounts: { id: { initialize: () => { throw new Error('SDK') } } } })
  render(<GoogleButton />)
  fireEvent.click(screen.getByText('Continue with Gmail'))
  expect((await screen.findByRole('alert')).textContent).toContain('Google sign-in could not load in this browser')
})

it('uses a session-bound enrollment challenge without requesting a password', async () => {
  const onProof = vi.fn()
  const initialize = vi.fn()
  vi.stubGlobal('google', { accounts: { id: { initialize, renderButton: vi.fn() } } })
  const requests = vi.fn(async () => Response.json({ client_id: 'test', nonce: 'nonce', browser: 'private' }))
  vi.stubGlobal('fetch', requests)
  const { container } = render(<GoogleButton token="session" reauth={{ action: 'enroll', onProof }} />)
  expect(container.querySelector('input')).toBeNull()
  fireEvent.click(screen.getByRole('button'))
  await waitFor(() => expect(initialize).toHaveBeenCalledOnce())
  expect(requests).toHaveBeenCalledWith('/api/pri/v1/auth/google/totp/nonce', expect.objectContaining({
    body: JSON.stringify({ action: 'enroll' }),
  }))
  await initialize.mock.calls[0]![0].callback({ credential: 'signed' })
  expect(onProof).toHaveBeenCalledWith({ credential: 'signed', browser: 'private' })
  expect(requests).toHaveBeenCalledOnce()
})

it('uses a session-bound first password challenge without requesting a password', async () => {
  const onProof = vi.fn()
  const initialize = vi.fn()
  vi.stubGlobal('google', { accounts: { id: { initialize, renderButton: vi.fn() } } })
  const requests = vi.fn(async () => Response.json({ client_id: 'test', nonce: 'nonce', browser: 'private' }))
  vi.stubGlobal('fetch', requests)
  const { container } = render(<GoogleButton token="session" reauth={{ action: 'password', onProof }} />)
  expect(container.querySelector('input')).toBeNull()
  fireEvent.click(screen.getByRole('button'))
  await waitFor(() => expect(initialize).toHaveBeenCalledOnce())
  expect(requests).toHaveBeenCalledWith('/api/pri/v1/auth/google/password/nonce', expect.objectContaining({
    body: JSON.stringify({}),
  }))
  await initialize.mock.calls[0]![0].callback({ credential: 'signed' })
  expect(onProof).toHaveBeenCalledWith({ credential: 'signed', browser: 'private' })
  expect(requests).toHaveBeenCalledOnce()
})

it.each([
  [503, 'login_email_unavailable', /new device/i],
  [503, '', /service is temporarily unavailable/],
  [401, '', /Google verification failed/],
  [429, '', /Too many/],
] as const)('distinguishes Google callback failures %s %s', async (status, code, expected) => {
  const initialize = vi.fn()
  vi.stubGlobal('google', { accounts: { id: { initialize, renderButton: vi.fn() } } })
  vi.stubGlobal('fetch', async (url: string) => url.endsWith('/nonce')
    ? Response.json({ client_id: 'test', nonce: 'nonce', browser: 'private' })
    : Response.json({ code }, { status }))
  render(<GoogleButton />)
  fireEvent.click(screen.getByText('Continue with Gmail'))
  await waitFor(() => expect(initialize).toHaveBeenCalledOnce())
  await initialize.mock.calls[0]![0].callback({ credential: 'fixture' })
  expect((await screen.findByRole('alert')).textContent).toMatch(expected)
})
