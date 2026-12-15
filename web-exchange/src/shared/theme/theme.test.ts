// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getPref, resetPrefsForTest } from '../prefs/prefs'
import { applyTheme, cssVar, currentTheme, currentUpDown, setTheme, setUpDown, systemTheme } from './theme'

const stubScheme = (light: boolean) => vi.stubGlobal('matchMedia', (q: string) => ({ matches: light && q.includes('light') }))

beforeEach(() => {
  localStorage.clear()
  resetPrefsForTest()
  delete document.documentElement.dataset['theme']
  delete document.documentElement.dataset['updown']
})
afterEach(() => vi.unstubAllGlobals())

describe('theme and up/down colour scheme', () => {
  it('first visit follows the system setting; dark when the system has no preference or matchMedia is missing', () => {
    expect(systemTheme()).toBe('dark')
    stubScheme(true)
    expect(systemTheme()).toBe('light')
    expect(currentTheme()).toBe('light')
    stubScheme(false)
    expect(currentTheme()).toBe('dark')
    vi.stubGlobal('matchMedia', () => { throw new Error('unsupported') })
    expect(systemTheme()).toBe('dark')
  })

  it('a choice is remembered and wins over the system setting', () => {
    stubScheme(true)
    setTheme('dark')
    expect(getPref('theme')).toBe('dark')
    expect(currentTheme()).toBe('dark')
    expect(document.documentElement.dataset['theme']).toBe('dark')
  })

  it('writes theme and up/down scheme onto <html>; green-up is the default', () => {
    applyTheme()
    expect(document.documentElement.dataset).toMatchObject({ theme: 'dark', updown: 'green-up' })
    setUpDown('red-up')
    expect(currentUpDown()).toBe('red-up')
    expect(document.documentElement.dataset).toMatchObject({ theme: 'dark', updown: 'red-up' })
  })

  it('cssVar reads a resolved variable and falls back when the style sheet gives nothing', () => {
    expect(cssVar('--up', 'fallback')).toBe('fallback')
    document.documentElement.style.setProperty('--up', ' #2ebd85 ')
    expect(cssVar('--up')).toBe('#2ebd85')
    document.documentElement.style.removeProperty('--up')
  })
})
