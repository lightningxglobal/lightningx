// @vitest-environment jsdom
import { act, cleanup, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getPref, PREF_KEYS, resetPrefsForTest, setPref, usePref, type PrefKey } from './prefs'
import { DEFAULT_INDICATORS } from './chartIndicators'

beforeEach(() => {
  localStorage.clear()
  resetPrefsForTest()
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe('preferences: the only module that touches localStorage', () => {
  it('allows only the documented preference keys', () => {
    expect([...PREF_KEYS].sort()).toEqual(['chartIndicators', 'chartTradeMarkers', 'confirmOrder', 'hideAmounts', 'hideSmallBalances', 'klineInterval', 'language', 'lastSymbol', 'theme', 'upDown'])
  })

  it('round-trips a value under its own namespaced storage key', () => {
    expect(getPref('theme')).toBeNull()
    setPref('theme', 'light')
    expect(getPref('theme')).toBe('light')
    expect(localStorage.getItem('matching.pref.theme')).toBe('"light"')
    setPref('theme', null)
    expect(getPref('theme')).toBeNull()
    expect(localStorage.length).toBe(0)
  })

  it('rejects a key outside the whitelist at run time too (a call that bypasses the types)', () => {
    expect(() => setPref('token' as PrefKey, 'secret' as never)).toThrow(/not a preference key/)
    expect(() => getPref('token' as PrefKey)).toThrow(/not a preference key/)
    expect(localStorage.length).toBe(0)
  })

  it('rejects a value its key does not allow, so free text (a token, a password) cannot be stored under any key', () => {
    expect(() => setPref('theme', 'eyJhbGciOi.token' as never)).toThrow(/invalid value/)
    expect(() => setPref('lastSymbol', 'tok-1 secret')).toThrow(/invalid value/)
    expect(() => setPref('confirmOrder', 'yes' as never)).toThrow(/invalid value/)
    expect(localStorage.length).toBe(0)
  })

  it('treats a stored value that is corrupt or not allowed as never stored', () => {
    localStorage.setItem('matching.pref.theme', '{broken')
    localStorage.setItem('matching.pref.upDown', '"purple-up"')
    localStorage.setItem('matching.pref.klineInterval', '"4h"')
    expect(getPref('theme')).toBeNull()
    expect(getPref('upDown')).toBeNull()
    expect(getPref('klineInterval')).toBe('4h')
  })

  it('keeps working in memory when storage throws (private mode)', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('denied') })
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('denied') })
    expect(getPref('confirmOrder')).toBeNull()
    setPref('confirmOrder', false)
    expect(getPref('confirmOrder')).toBe(false)
  })

  it('usePref re-renders the component when the preference changes', () => {
    const Probe = () => <span data-testid="v">{String(usePref('lastSymbol'))}</span>
    render(<Probe />)
    expect(screen.getByTestId('v').textContent).toBe('null')
    act(() => setPref('lastSymbol', 'ETH_USDT'))
    expect(screen.getByTestId('v').textContent).toBe('ETH_USDT')
  })
})
it('does not read or persist extra indicator settings fields', () => {
  const extraRoot = { ...DEFAULT_INDICATORS, extra: 'untrusted text' }
  const extraItem = { ...DEFAULT_INDICATORS, ma: { ...DEFAULT_INDICATORS.ma, extra: 'untrusted text' } }
  for (const value of [extraRoot, extraItem]) {
    localStorage.setItem('matching.pref.chartIndicators', JSON.stringify(value))
    resetPrefsForTest()
    expect(getPref('chartIndicators')).toBeNull()
    expect(() => setPref('chartIndicators', value)).toThrow()
  }
})
