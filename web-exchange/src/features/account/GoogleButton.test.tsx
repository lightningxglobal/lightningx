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
