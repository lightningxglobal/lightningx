import { currentToken } from '../session'

// The reference mode is for the imported Go contract suite only.
export const rust = import.meta.env['VITE_BACKEND'] !== 'reference'

export class RustError extends Error {
  constructor(readonly status: number, readonly retryAfterMs = 0, readonly loginEmailUnavailable = false) {
    super('Rust API HTTP ' + status)
  }
}

export async function read<T>(path: string, token?: string, body?: object, signal?: AbortSignal, method = 'POST', idempotencyKey?: string): Promise<T> {
  const headers = new Headers()
  if (idempotencyKey) headers.set("Idempotency-Key",idempotencyKey)
  if (token) headers.set('Authorization', 'Bearer ' + currentToken(token))
  if (body) headers.set('Content-Type', 'application/json')
  const timeout = AbortSignal.timeout(10000)
  const prefix = /^(instruments|prices|tickers|klines|market-trades|funding|funding-history|funding-samples)([?]|$)/.test(path)
    ? '/api/pub/v1/'
    : /^(orders|fills|funding-account|funding-payments|ledger|futures-pnl)([?]|$)|^transfers[?]/.test(path)
      ? '/api/pri/v1/history/'
      : '/api/pri/v1/'
  const response = await fetch(prefix + path, {
    headers,
    signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
    ...(body ? { method, body: JSON.stringify(body) } : {}),
  })
  if (response.status === 429 && path === 'test-coins') {
    const result = await response.json() as {retry_after_ms?: number}
    throw new RustError(429, result.retry_after_ms)
  }
  if (response.status === 503 && (path === 'auth/google' || path === 'auth/login' || path === 'auth/login/mfa')) {
    const reason = await response.json().catch(() => null) as { code?: string } | null
    throw new RustError(503, 0, reason?.code === 'login_email_unavailable')
  }
  if (!response.ok) throw new RustError(response.status)
  if (response.status === 204) return undefined as T
  return response.json()
}

export function grant({ token }: { token: string }) {
  // The server validates the JWT. Its expiry is only used here to schedule renewal.
  const payload = token.split('.')[1]!
  const { exp } = JSON.parse(atob(payload.replaceAll('-', '+').replaceAll('_', '/'))) as { exp: number }
  if (!Number.isSafeInteger(exp) || exp * 1000 <= Date.now()) throw new Error('Expired token')
  return { token, accessExpiresAt: new Date(exp * 1000).toISOString(), expiresInS: exp - Math.floor(Date.now() / 1000) }
}
export function currentUser(token: string): string {
  const p = JSON.parse(atob(token.split('.')[1]!.replaceAll('-', '+').replaceAll('_', '/'))) as { email: string }
  return p.email
}
