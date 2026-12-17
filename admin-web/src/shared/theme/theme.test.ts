import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { THEME_STORAGE_KEY, initTheme, setTheme, toggleTheme, useTheme } from './theme.ts'

const root = () => document.documentElement

describe('主题偏好', () => {
  beforeEach(() => {
    window.localStorage.clear()
    delete root().dataset['theme']
  })
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('默认 system：不设 data-theme，由系统偏好决定', () => {
    expect(initTheme()).toBe('system')
    expect(root().dataset['theme']).toBeUndefined()
    expect(useTheme().preference.value).toBe('system')
  })

  it('持久化往返：设置后再 init 能读回并应用', () => {
    setTheme('dark')
    expect(root().dataset['theme']).toBe('dark')
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark')
    delete root().dataset['theme']
    expect(initTheme()).toBe('dark')
    expect(root().dataset['theme']).toBe('dark')
    setTheme('light')
    expect(initTheme()).toBe('light')
    expect(root().dataset['theme']).toBe('light')
  })

  it('切回 system 会移除 data-theme 并跟随系统', () => {
    setTheme('dark')
    setTheme('system')
    expect(root().dataset['theme']).toBeUndefined()
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('system')
  })

  it('存储里是非法值时回退 system', () => {
    window.localStorage.setItem(THEME_STORAGE_KEY, 'neon')
    expect(initTheme()).toBe('system')
  })

  it('localStorage 读写都抛错时仍可用', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('denied')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('denied')
    })
    expect(initTheme()).toBe('system')
    expect(() => setTheme('dark')).not.toThrow()
    expect(root().dataset['theme']).toBe('dark')
    expect(useTheme().preference.value).toBe('dark')
  })

  it('存储里只有偏好枚举，没有别的键', () => {
    setTheme('dark')
    expect(window.localStorage.length).toBe(1)
  })

  it('toggleTheme：浅↔深互切，存的仍是单个枚举值', () => {
    setTheme('light')
    toggleTheme()
    expect(root().dataset['theme']).toBe('dark')
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark')
    expect(useTheme().effective.value).toBe('dark')
    toggleTheme()
    expect(root().dataset['theme']).toBe('light')
    expect(window.localStorage.length).toBe(1)
  })

  it('toggleTheme：从 system 点一下切到与当前显示相反的一档（无 matchMedia 时当前显示浅色）', () => {
    setTheme('system')
    expect(useTheme().effective.value).toBe('light')
    toggleTheme()
    expect(useTheme().preference.value).toBe('dark')
  })

  it('toggleTheme：存储抛错时照样切换', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('denied')
    })
    setTheme('light')
    expect(() => toggleTheme()).not.toThrow()
    expect(root().dataset['theme']).toBe('dark')
  })
})
