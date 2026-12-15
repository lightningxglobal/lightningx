import { describe, expect, it } from 'vitest'
import { HOME, loginPath, nextFromSearch, safeNext, tradePath } from './paths'

describe('return address after login', () => {
  it('accepts a path inside the site, with its query and hash', () => {
    expect(safeNext('/history/ledger')).toBe('/history/ledger')
    expect(safeNext('/trade/BTC_USDT?x=1#y')).toBe('/trade/BTC_USDT?x=1#y')
  })

  it.each([null, undefined, '', 'markets', 'https://evil.example/', '//evil.example', '/\\evil.example', '/a\nb', '/a\u007fb', 'javascript:alert(1)'])(
    'falls back to home for %j (never an open redirect)',
    (next) => {
      expect(safeNext(next)).toBe(HOME)
    },
  )

  it('never returns to a login or registration page', () => {
    for (const p of ['/login', '/register?x=1', '/reset-password', '/verify-email#a']) expect(safeNext(p)).toBe(HOME)
  })

  it('loginPath carries the address only when it is worth returning to', () => {
    expect(loginPath()).toBe('/login')
    expect(loginPath(HOME)).toBe('/login')
    expect(loginPath('//evil.example')).toBe('/login')
    expect(loginPath('/trade/BTC_USDT?a=b')).toBe('/login?next=%2Ftrade%2FBTC_USDT%3Fa%3Db')
    expect(nextFromSearch('?next=%2Ftrade%2FBTC_USDT%3Fa%3Db')).toBe('/trade/BTC_USDT?a=b')
    expect(nextFromSearch('?next=https%3A%2F%2Fevil.example')).toBe(HOME)
    expect(nextFromSearch('')).toBe(HOME)
  })

  it('tradePath encodes the symbol', () => {
    expect(tradePath('BTC_USDT')).toBe('/trade/BTC_USDT')
    expect(tradePath('A/B')).toBe('/trade/A%2FB')
  })
})
