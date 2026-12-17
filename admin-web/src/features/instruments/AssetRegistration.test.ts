import { afterEach, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { ApiError, UnreachableError, type WriteOpts } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { mapError } from '../../api/errors.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { mountApp } from '../../test-utils.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import CatalogResult from './CatalogResult.vue'

const BTC = { id: '1', code: 'BTC', amount_scale: '8' }
const SOL = { id: '4', code: 'SOL', amount_scale: '9' }
const USDT = { id: '2', code: 'USDT', amount_scale: '5' }
const assetSelect = (w: VueWrapper, field: string) => w.get<HTMLSelectElement>(`[data-testid="field-inst-${field}"] select`)
const get = (w: VueWrapper, id: string) => w.get(`[data-testid="${id}"]`)
const has = (w: VueWrapper, id: string) => w.find(`[data-testid="${id}"]`).exists()
const input = (w: VueWrapper, id: string) => w.get(`[data-testid="${id}"] input`)
const wrappers: VueWrapper[] = []

afterEach(() => {
  for (const w of wrappers.splice(0)) w.unmount()
  resetUnresolved()
  localStorage.clear()
  sessionStorage.clear()
})

async function open(opts: { read?: boolean; write?: boolean; retry?: boolean; failRefresh?: boolean; assetState?: 'empty' | 'unavailable'; token?: string } = {}) {
  const token = opts.token ?? 'mock:instrument-admin'
  const base = createMockApi(() => token)
  const who = await base.whoami()
  const permissions = who.permissions.filter((p) => (opts.read !== false || p !== 'state.read') && p !== 'instrument.asset.register')
  if (opts.write) permissions.push('instrument.asset.register')
  let items = opts.assetState === 'empty' ? [] : [BTC, USDT]
  const getInstrumentAssets = vi.fn(async () => {
    if (opts.failRefresh && getInstrumentAssets.mock.calls.length === 2) throw new UnreachableError()
    return opts.assetState === 'unavailable' ? { status: 'unavailable' as const } : { status: 'ok' as const, items }
  })
  const registerInstrumentAsset = vi.fn(async (...[body]: [{ ref: string; amount_scale: number }, WriteOpts]) => {
    if (opts.retry && registerInstrumentAsset.mock.calls.length === 1) {
      throw new ApiError({ status: 503, errCode: 9001, errMsg: 'unknown', reason: 'catalog_unknown', retry: 'RETRY_SAME_REQUEST', retryAfterMs: '0', requestId: 'req-sol' })
    }
    const asset = { ...SOL, amount_scale: String(body.amount_scale) }
    items = [...items, asset]
    return { result: 'applied' as const, applied: true, replayed: opts.retry ?? false, derived_request_id: 'req-sol', ref: body.ref, asset }
  })
  const api = { ...base, whoami: async () => ({ ...who, permissions }), getInstrumentAssets, registerInstrumentAsset }
  const { wrapper: w } = await mountApp('/instruments', { token, api })
  wrappers.push(w)
  return { w, getInstrumentAssets, registerInstrumentAsset }
}

async function fill(w: VueWrapper) {
  expect(has(w, 'open-registerInstrumentAsset')).toBe(true)
  await get(w, 'open-registerInstrumentAsset').trigger('click')
  await input(w, 'field-asset-code').setValue('SOL')
  await input(w, 'field-ref').setValue('ASSET-77')
  await w.get('[data-testid="field-reason"] textarea').setValue('Register SOL for the catalog')
  await input(w, 'danger-confirm-input').setValue('SOL')
}

it('reads assets while hiding registration from a session without the asset permission', async () => {
  const { w, getInstrumentAssets } = await open()
  expect(getInstrumentAssets).toHaveBeenCalledTimes(1)
  expect(get(w, 'asset-row-BTC').findAll('td').map((cell) => cell.text())).toEqual(['1', 'BTC', '8'])
  expect(has(w, 'open-registerInstrumentAsset')).toBe(false)
})

it('skips the asset read without state.read', async () => {
  const { w, getInstrumentAssets } = await open({ read: false, write: true })
  expect(has(w, 'instruments-page')).toBe(false)
  expect(getInstrumentAssets).not.toHaveBeenCalled()
  expect(has(w, 'asset-catalog-card')).toBe(false)
})

it('requires the instrument management write tier even if the session lists the asset permission', async () => {
  const { w } = await open({ write: true, token: 'mock:account-admin' })
  expect(has(w, 'asset-row-BTC')).toBe(true)
  expect(has(w, 'open-registerInstrumentAsset')).toBe(false)
})

it('requires a valid scale and confirmation, then reloads assets without publishing a release', async () => {
  const { w, getInstrumentAssets, registerInstrumentAsset } = await open({ write: true })
  await fill(w)
  const submit = get(w, 'danger-submit')
  expect(submit.attributes('disabled')).toBeDefined()
  await input(w, 'field-asset-amount-scale').setValue('19')
  expect(submit.attributes('disabled')).toBeDefined()
  await input(w, 'field-asset-amount-scale').setValue('0')
  await input(w, 'danger-confirm-input').setValue('S0L')
  expect(submit.attributes('disabled')).toBeDefined()
  await input(w, 'danger-confirm-input').setValue('SOL')
  expect(submit.attributes('disabled')).toBeUndefined()
  await submit.trigger('click')
  await flushPromises()
  expect(registerInstrumentAsset).toHaveBeenCalledExactlyOnceWith(
    { ref: 'ASSET-77', reason: 'Register SOL for the catalog', code: 'SOL', amount_scale: 0 },
    expect.objectContaining({ idempotencyKey: expect.any(String) }),
  )
  expect(getInstrumentAssets).toHaveBeenCalledTimes(2)
  expect(get(w, 'asset-row-SOL').findAll('td').map((cell) => cell.text())).toEqual(['4', 'SOL', '0'])
  expect(get(w, 'asset-registered').text()).toContain('SOL')
  expect(has(w, 'catalog-published')).toBe(false)
})

it('keeps the write receipt and offers a retry when refreshing assets fails', async () => {
  const { w, getInstrumentAssets } = await open({ write: true, failRefresh: true })
  expect(has(w, 'asset-row-BTC')).toBe(true)
  await fill(w)
  await input(w, 'field-asset-amount-scale').setValue('9')
  await get(w, 'danger-submit').trigger('click')
  await flushPromises()
  expect(getInstrumentAssets).toHaveBeenCalledTimes(2)
  expect(get(w, 'asset-registered').text()).toContain('SOL')
  expect(has(w, 'assets-unavailable')).toBe(true)
  expect(has(w, 'asset-row-BTC')).toBe(false)
  expect(has(w, 'open-registerInstrumentAsset')).toBe(false)
  await get(w, 'danger-close').trigger('click')
  await get(w, 'asset-retry').trigger('click')
  await flushPromises()
  expect(getInstrumentAssets).toHaveBeenCalledTimes(3)
  expect(has(w, 'assets-unavailable')).toBe(false)
  expect(has(w, 'asset-row-SOL')).toBe(true)
  expect(has(w, 'open-registerInstrumentAsset')).toBe(true)
})

it('replays an unknown registration with the original request body and key', async () => {
  const { w, getInstrumentAssets, registerInstrumentAsset } = await open({ write: true, retry: true })
  await fill(w)
  await input(w, 'field-asset-amount-scale').setValue('9')
  await get(w, 'danger-submit').trigger('click')
  await flushPromises()
  expect(getInstrumentAssets).toHaveBeenCalledTimes(1)
  const message = get(w, 'result-catalog_unknown').text()
  expect(message).toContain('资产可能已登记')
  expect(message).not.toContain('release')
  await get(w, 'danger-replay').trigger('click')
  await flushPromises()
  const attempts = registerInstrumentAsset.mock.calls
  expect(attempts).toHaveLength(2)
  expect(attempts[1]![0]).toEqual(attempts[0]![0])
  expect(attempts[1]![1].idempotencyKey).toBe(attempts[0]![1].idempotencyKey)
  expect(has(w, 'asset-row-SOL')).toBe(true)
})

it('uses only authoritative asset codes and offers a newly registered asset on the same page', async () => {
  const { w, getInstrumentAssets } = await open({ write: true })
  await get(w, 'open-registerInstrument').trigger('click')
  expect(w.find('[data-testid="field-inst-base_asset"] select').exists()).toBe(true)
  for (const field of ['base_asset', 'quote_asset', 'settle_asset']) {
    const select = assetSelect(w, field).element
    expect(Array.from(select.options, (option) => option.value)).toEqual(['', 'BTC', 'USDT'])
    expect(select.value).toBe('')
  }
  await get(w, 'danger-close').trigger('click')
  await fill(w)
  await input(w, 'field-asset-amount-scale').setValue('9')
  await get(w, 'danger-submit').trigger('click')
  await flushPromises()
  await get(w, 'danger-close').trigger('click')
  await get(w, 'open-registerInstrument').trigger('click')
  for (const field of ['base_asset', 'quote_asset', 'settle_asset']) {
    expect(Array.from(assetSelect(w, field).element.options, (option) => option.value)).toEqual(['', 'BTC', 'USDT', 'SOL'])
  }
  await assetSelect(w, 'quote_asset').setValue('USDT')
  await assetSelect(w, 'settle_asset').setValue('BTC')
  await assetSelect(w, 'base_asset').setValue('SOL')
  expect(assetSelect(w, 'quote_asset').element.value).toBe('USDT')
  expect(assetSelect(w, 'settle_asset').element.value).toBe('BTC')
  const request = JSON.parse(w.get('[data-testid="danger-request"] pre').text())
  expect(request.instrument).toMatchObject({ base_asset: 'SOL', quote_asset: 'USDT', settle_asset: 'BTC' })
  expect(getInstrumentAssets).toHaveBeenCalledTimes(2)
})

it.each(['empty', 'unavailable'] as const)('disables asset selection and submission when the asset catalog is %s', async (assetState) => {
  const { w } = await open({ assetState })
  await get(w, 'open-registerInstrument').trigger('click')
  expect(w.find('[data-testid="field-inst-base_asset"] select').exists()).toBe(true)
  for (const field of ['base_asset', 'quote_asset', 'settle_asset']) {
    const select = assetSelect(w, field).element
    expect(select.disabled).toBe(true)
    expect(Array.from(select.options, (option) => option.value)).toEqual([''])
  }
  expect(get(w, 'danger-submit').attributes('disabled')).toBeDefined()
})

function renderUnknownAsset(details: Record<string, string> = {}) {
  const data = Object.entries({ reason: 'unknown_asset', ...details }).map(([name, value]) => ({ name, value }))
  const info = mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'refused', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'req-instrument', data }), { operationId: 'registerInstrument' })
  const w = mount(CatalogResult, { props: { info }, global: { plugins: [createI18n({ legacy: false, locale: 'en', messages: { en } })] } })
  wrappers.push(w)
  return get(w, 'catalog-refused-unknown_asset').text()
}

it.each([
  ['base_asset', 'Base asset'],
  ['quote_asset', 'Quote asset'],
  ['settle_asset', 'Settlement asset'],
])('identifies the unknown %s and its code', (asset_field, label) => {
  expect(renderUnknownAsset({ asset_field, asset_code: 'MISSING' })).toContain(`${label} MISSING`)
})

it('keeps the generic message for older receipts and unknown field names', () => {
  expect(renderUnknownAsset()).toContain('register the asset first')
  const text = renderUnknownAsset({ asset_field: 'unrecognized_field', asset_code: 'MISSING' })
  expect(text).toContain('register the asset first')
  expect(text).not.toContain('unrecognized_field')
})
