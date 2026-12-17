export interface Asset {
  asset_id: number
  code: string
  name: string
  active: boolean
  display_scale: number
}
export interface Instrument {
  instrument_id: number
  symbol: string
  display_name?: string
  matcher_instance_id?: number
  lifecycle: string
  trading_mode: string
  rules?: object
  risk_tiers?: object[]
  funding?: object
}
export interface Snapshot {
  version: number
  operations?: { id: string; at: string; target: string; state: string }[]
  instruments: Instrument[]
  assets: Asset[]
}

const permissions = {
  newAsset: 'instrument.asset.register', editAsset: 'instrument.asset.register', newInstrument: 'instrument.register',
  edit: 'instrument.update', rules: 'instrument.update', 'risk-tiers': 'instrument.update', funding: 'instrument.update',
  list: 'instrument.list', halt: 'trading.halt', resume: 'trading.resume', 'close-only': 'trading.close_only', delist: 'instrument.delist',
}
export type Action = keyof typeof permissions

export function actionsFor(state: string, mode: string): Action[] {
  if (state !== 'LISTED' && state !== 'PRELISTED') return []
  const actions: Action[] = ['edit', 'rules', 'risk-tiers', 'funding']
  if (state === 'PRELISTED') actions.push('list')
  else if (mode === 'HALTED') actions.push('resume', 'close-only', 'delist')
  else if (mode === 'OPEN') actions.push('halt', 'close-only')
  else if (mode === 'CLOSE_ONLY') actions.push('halt', 'resume')
  return actions
}

export function commandFor(action: Action, item?: Asset | Instrument) {
  const command = (method: string, path: string, body: unknown, target: string) =>
    ({ action, method, path, body, target, permission: permissions[action] })
  if (action === 'newAsset') return command('POST', '/assets', { code: '', name: '', scale: null, display_scale: null, active: false }, '')
  if (action === 'newInstrument') return command('POST', '/instruments', {
    symbol: '', display_name: '', product_type: 'PERPETUAL', payoff_type: 'LINEAR', qty_unit: 'BASE_ASSET',
    underlying_asset_id: null, quote_asset_id: null, settlement_asset_id: null, margin_asset_id: null,
    multiplier: '1', multiplier_asset_id: null, price_scale: null, qty_scale: null, matcher_instance_id: null,
  }, '')
  if (!item) throw new Error('Missing target')
  if (action === 'editAsset' && 'asset_id' in item) {
    const { name, active, display_scale } = item
    return command('PUT', '/assets/' + item.asset_id, { name, active, display_scale }, item.code)
  }
  if (!('instrument_id' in item) || !actionsFor(item.lifecycle, item.trading_mode).includes(action)) throw new Error('Invalid instrument transition')
  const base = '/instruments/' + item.instrument_id
  if (action === 'edit') return command('PUT', base, { display_name: item.display_name, matcher_instance_id: item.matcher_instance_id }, item.symbol)
  if (action === 'rules') return command('PUT', base + '/rules', item.rules ?? {
    tick_size: '', min_price: '', limit_qty_step: '', limit_min_qty: '', market_qty_step: '', market_min_qty: '',
    max_leverage: null, default_leverage: null, isolated_enabled: false, cross_enabled: false, adl_enabled: false,
  }, item.symbol)
  if (action === 'risk-tiers') return command('PUT', base + '/risk-tiers', item.risk_tiers ?? [], item.symbol)
  if (action === 'funding') return command('PUT', base + '/funding', item.funding ?? {
    funding_interval_secs: null, funding_anchor_time: '', interest_rate: '', funding_rate_cap: '', funding_rate_floor: '',
    premium_clamp: '', impact_notional: '', enabled: false,
  }, item.symbol)
  return command('POST', base + '/' + action, null, item.symbol)
}
