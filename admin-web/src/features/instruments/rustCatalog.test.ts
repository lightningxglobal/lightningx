import { describe, expect, it } from 'vitest'
import { actionsFor, commandFor } from './rustCatalog.ts'

describe('lightning-data', () => {
  it('only permits delisting a halted instrument', () => {
    expect(actionsFor('LISTED', 'OPEN')).not.toContain('delist')
    expect(actionsFor('LISTED', 'HALTED')).toContain('delist')
    expect(actionsFor('DELISTED', 'HALTED')).toEqual([])
    expect(actionsFor('PRELISTED', 'HALTED')).toContain('list')
  })
  it('uses numeric IDs and exact tick strings', () => {
    const asset = { asset_id: 4, code: 'BTC', name: 'Bitcoin', active: true, display_scale: 2 }
    const item = { instrument_id: 17, symbol: 'BTC_USDT', lifecycle: 'LISTED', trading_mode: 'OPEN', rules: { tick_size: '0.00000100' } }
    expect(commandFor('rules', item)).toMatchObject({ path: '/instruments/17/rules', method: 'PUT', body: item.rules })
    expect(commandFor('halt', item)).toMatchObject({ path: '/instruments/17/halt', method: 'POST', permission: 'trading.halt' })
    expect(commandFor('editAsset', asset).body).toEqual({ name: 'Bitcoin', active: true, display_scale: 2 })
    expect(() => commandFor('halt', asset)).toThrow()
  })
})
