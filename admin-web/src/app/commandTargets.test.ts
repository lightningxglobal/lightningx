import { describe, expect, it } from 'vitest'
import { entityPath, readPlaces, visitPlace, savePlaces } from './commandTargets.ts'

describe('command destinations and operator preferences', () => {
  it('matches the wire ranges without rounding identifiers', () => {
    expect(entityPath('account', '18446744073709551615')).toBe('/accounts/18446744073709551615')
    expect(entityPath('account', '18446744073709551616')).toBeNull()
    expect(entityPath('user', '9223372036854775807')).toBe('/users/9223372036854775807')
    expect(entityPath('user', '9223372036854775808')).toBeNull()
    expect(entityPath('symbol', 'BTC_USDT')).toBe('/market/BTC_USDT')
    expect(entityPath('account', '0001')).toBeNull()
    expect(entityPath('subsystem', '../login')).toBeNull()
  })
  it('keeps eight distinct recent places per operator and rejects arbitrary persisted URLs', () => {
    const prefs = { recent: [] as string[], favorites: ['/market/BTC_USDT'] }
    for (let i=1; i<=10; i++) visitPlace(prefs, '/accounts/'+i)
    visitPlace(prefs, '/accounts/9')
    visitPlace(prefs, '/pricing?token=private')
    expect(prefs.recent).toEqual(['/accounts/9','/accounts/10','/accounts/8','/accounts/7','/accounts/6','/accounts/5','/accounts/4','/accounts/3'])
    savePlaces('operator-a', prefs)
    expect(readPlaces('operator-a')).toEqual(prefs)
    savePlaces('operator-b', { recent: ['/login?token=example'], favorites:['https://elsewhere.invalid/'] })
    expect(localStorage.getItem('admin-web.places.operator-b')).not.toContain('example')
    expect(readPlaces('operator-b')).toEqual({ recent: [], favorites: [] })
    expect(JSON.stringify(readPlaces('operator-a'))).not.toContain('private')
  })
})
