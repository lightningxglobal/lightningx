// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { Retry, WsFrame } from '../../api/types'
import { i18n } from '../i18n'
import { ErrorDetail, ErrorNotice } from '../ui'
import { capabilityState, isChannelNotEnabled, isKlineIntervalUnavailable, isNotEnabled, markCapability, resetCapabilitiesForTest, useCapability, withCapability } from './capability'
import { canRetry, codeOf, copyForCode, describeError, dispositionOf, isAuthLost, isMfaRequired, isRateLimited, isScopeDenied, isTemporarilyUnavailable, newIdempotencyKey, retryAfterMs } from './errors'

const apiError = (status: number, code: number, retry: Retry = 'RETRY_NEVER', msg = '服务端原文', retryAfterMs = 0n) =>
  new ApiError(status, { errCode: code, errMsg: msg, retry, retryAfterMs, requestId: 'req-42' }, `${code} ${msg}`)

beforeEach(resetCapabilitiesForTest)
afterEach(async () => {
  cleanup()
  await i18n.changeLanguage('en')
})

describe('error copy: the site speaks for itself, in the interface language', () => {
  it('uses the site copy for the code and keeps the server text only for the details', async () => {
    const e = apiError(401, 2010, 'RETRY_NEVER', '用户名或密码错误')
    const en = describeError(e)
    expect(en).toMatchObject({ code: 2010, requestId: 'req-42', serverMessage: '用户名或密码错误' })
    expect(en.message).toBe(copyForCode(2010))
    expect(en.message).not.toContain('用户名')
    await i18n.changeLanguage('zh-Hant')
    const zh = describeError(e)
    expect(zh.message).not.toBe(en.message)
    expect(zh.message).toBe(i18n.t('errors:code.c2010'))
  })

  it('a code without copy gets the generic message plus details; a scenario-specific wording wins over both', () => {
    const e = apiError(418, 7777)
    expect(copyForCode(7777)).toBeNull()
    expect(describeError(e)).toEqual({ message: i18n.t('errors:generic'), code: 7777, requestId: 'req-42', serverMessage: '服务端原文' })
    expect(describeError(e, 'Could not move the funds.').message).toBe('Could not move the funds.')
    expect(describeError(apiError(401, 2010), 'Wrong verification code.').message).toBe('Wrong verification code.')
  })

  it('failures without an envelope are told apart: network, unreadable reply, renewed session, anything else', () => {
    expect(describeError(new ApiError(0, null, '网络不可达：Failed to fetch', 'network'))).toEqual({ message: i18n.t('errors:network'), code: null, requestId: null, serverMessage: '网络不可达：Failed to fetch' })
    expect(describeError(new ApiError(200, null, 'x', 'bad-response')).message).toBe(i18n.t('errors:badResponse'))
    expect(describeError(new ApiError(0, null, 'x', 'session-renewed')).message).toBe(i18n.t('errors:sessionRenewed'))
    expect(describeError(new ApiError(502, null, 'HTTP 502')).message).toBe(i18n.t('errors:generic'))
    expect(describeError(new Error('boom'))).toEqual({ message: i18n.t('errors:generic'), code: null, requestId: null, serverMessage: 'boom' })
    expect(describeError('weird').serverMessage).toBe('weird')
    expect(describeError(apiError(500, 9003, 'RETRY_BACKOFF', 'x')).requestId).toBe('req-42')
    expect(describeError(new ApiError(500, { errCode: 9003, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: 0n, requestId: '' }, 'x')).requestId).toBeNull()
  })
})

describe('disposition comes from the envelope retry field, never from the HTTP status', () => {
  it.each([
    ['RETRY_NEVER', 'never', false],
    ['RETRY_AFTER_OWN_ACTION', 'own-action', false],
    ['RETRY_AFTER_WAIT', 'wait', true],
    ['RETRY_BACKOFF', 'backoff', true],
  ] as const)('%s → %s (retry button: %s), whatever the status', (retry, disposition, retryable) => {
    for (const status of [400, 409, 429, 503]) {
      const e = apiError(status, 6012, retry, 'x', 200n)
      expect(dispositionOf(e)).toBe(disposition)
      expect(canRetry(e)).toBe(retryable)
      expect(retryAfterMs(e)).toBe(200n)
    }
  })

  it('no envelope: disposition unknown, retry allowed, no wait known', () => {
    const e = new ApiError(0, null, 'x', 'network')
    expect([dispositionOf(e), canRetry(e), retryAfterMs(e), codeOf(e)]).toEqual(['unknown', true, 0n, null])
    expect(dispositionOf(new Error('x'))).toBe('unknown')
  })

  it('the codes with a fixed handling (plan 7.3) are recognised by code', () => {
    expect(isAuthLost(apiError(401, 2009))).toBe(true)
    expect(isScopeDenied(apiError(403, 2015))).toBe(true)
    expect(isMfaRequired(apiError(401, 2016))).toBe(true)
    expect(isRateLimited(apiError(429, 3014, 'RETRY_AFTER_WAIT'))).toBe(true)
    expect([9001, 9003, 9002].map((c) => isTemporarilyUnavailable(apiError(503, c)))).toEqual([true, true, false])
    expect(isAuthLost(apiError(401, 2010))).toBe(false)
    expect(isAuthLost(new Error('2009'))).toBe(false)
  })

  it('idempotency keys are fresh UUIDs', () => {
    const a = newIdempotencyKey()
    expect(a).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/)
    expect(newIdempotencyKey()).not.toBe(a)
  })
})

describe('error details and notice', () => {
  it('details are collapsed by default and reveal code, request id and the server text on demand', () => {
    render(<ErrorDetail error={apiError(422, 1013, 'RETRY_NEVER', '价格不符最小变动价位')} />)
    const toggle = screen.getByRole('button', { name: 'Details' })
    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    expect(screen.queryByText('价格不符最小变动价位')).toBeNull()
    fireEvent.click(toggle)
    expect(screen.getByRole('button', { name: 'Hide details' }).getAttribute('aria-expanded')).toBe('true')
    expect(screen.getByText('1013')).toBeTruthy()
    expect(screen.getByText('req-42')).toBeTruthy()
    expect(screen.getByText('价格不符最小变动价位').getAttribute('lang')).toBe('zh-Hans')
  })

  it('an error that is not from the API still shows what it said under details', () => {
    render(<ErrorDetail error={new Error('boom')} />)
    fireEvent.click(screen.getByRole('button', { name: 'Details' }))
    expect(screen.getByText('boom')).toBeTruthy()
    expect(screen.queryByText('Error code')).toBeNull()
    expect(screen.queryByText('Request ID')).toBeNull()
  })

  it('the notice shows the site copy, offers retry only when the envelope allows it, and never shows the server text up front', () => {
    const onRetry = vi.fn()
    const { rerender } = render(<ErrorNotice error={apiError(503, 9003, 'RETRY_BACKOFF', '读投影不可用')} onRetry={onRetry} />)
    const alert = screen.getByRole('alert')
    expect(alert.textContent).toContain(copyForCode(9003) as string)
    expect(alert.textContent).not.toContain('读投影不可用')
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(onRetry).toHaveBeenCalledTimes(1)
    rerender(<ErrorNotice error={apiError(422, 1013, 'RETRY_NEVER')} onRetry={onRetry} />)
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
    rerender(<ErrorNotice error={apiError(503, 9003, 'RETRY_BACKOFF')} onRetry={onRetry} retrying scenario="Transfer did not go through." />)
    expect(screen.getByRole('alert').textContent).toContain('Transfer did not go through.')
    expect((screen.getByRole('button', { name: 'Retry' }) as HTMLButtonElement).disabled).toBe(true)
    rerender(<ErrorNotice error={apiError(503, 9003, 'RETRY_BACKOFF')} />)
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
  })
})

describe('capabilities that are not enabled (plan 7.4): judged from the first reply, no probing', () => {
  it('only a 404 carrying the 1017 envelope means "route not registered"', () => {
    expect(isNotEnabled(apiError(404, 1017))).toBe(true)
    expect(isNotEnabled(new ApiError(404, null, 'HTTP 404'))).toBe(false) // 代理层的裸 404
    expect(isNotEnabled(apiError(422, 1001))).toBe(false)
    expect(isNotEnabled(apiError(404, 6010))).toBe(false)
    expect(isNotEnabled(new Error('404'))).toBe(false)
  })

  it('a 1004 error frame means the channel does not exist on this connection', () => {
    const frame = (code: number, channel: string | null): WsFrame => ({ kind: 'error', channel, envelope: { errCode: code, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' } })
    expect(isChannelNotEnabled(frame(1004, 'account'))).toBe(true)
    expect(isChannelNotEnabled(frame(1004, 'account'), 'account')).toBe(true)
    expect(isChannelNotEnabled(frame(1004, 'account'), 'positions')).toBe(false)
    expect(isChannelNotEnabled(frame(9003, 'account'))).toBe(false)
    expect(isChannelNotEnabled({ kind: 'subscribed', channel: 'account' })).toBe(false)
  })

  it('withCapability records the verdict: success → available, 404/1017 → unavailable, any other failure → no verdict; errors still propagate', async () => {
    expect(capabilityState('ledger')).toBe('unknown')
    await expect(withCapability('ledger', async () => { throw apiError(503, 9003, 'RETRY_BACKOFF') })).rejects.toBeInstanceOf(ApiError)
    expect(capabilityState('ledger')).toBe('unknown')
    await expect(withCapability('ledger', async () => { throw apiError(404, 1017) })).rejects.toBeInstanceOf(ApiError)
    expect(capabilityState('ledger')).toBe('unavailable')
    expect(await withCapability('accounts', async () => 7)).toBe(7)
    expect(capabilityState('accounts')).toBe('available')
    expect(capabilityState('test-coins')).toBe('unknown') // 一项能力的结论不波及别的
  })

  it('klines: 422/1001 on the 4h or 1d interval means that interval is not available here; on any other interval it is a real error', () => {
    const bad = apiError(422, 1001)
    expect(['4h', '1d'].map((i) => isKlineIntervalUnavailable(bad, i))).toEqual([true, true])
    expect(['1m', '5m', '15m', '1h', '2h'].map((i) => isKlineIntervalUnavailable(bad, i))).toEqual([false, false, false, false, false])
    expect(isKlineIntervalUnavailable(apiError(404, 1017), '4h')).toBe(false)
    expect(isKlineIntervalUnavailable(apiError(400, 1001), '4h')).toBe(false)
    expect(isKlineIntervalUnavailable(apiError(422, 1004), '1d')).toBe(false)
    expect(isKlineIntervalUnavailable(new Error('x'), '1d')).toBe(false)
  })

  it('useCapability re-renders when the verdict arrives', () => {
    const Probe = () => <span data-testid="c">{useCapability('api-keys')}</span>
    render(<Probe />)
    expect(screen.getByTestId('c').textContent).toBe('unknown')
    act(() => markCapability('api-keys', 'unavailable'))
    expect(screen.getByTestId('c').textContent).toBe('unavailable')
    act(() => markCapability('api-keys', 'unavailable'))
    expect(screen.getByTestId('c').textContent).toBe('unavailable')
  })
})
