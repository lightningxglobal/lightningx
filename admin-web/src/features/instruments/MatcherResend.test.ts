import { afterEach, expect, it, onTestFinished, vi } from 'vitest'
import type { VueWrapper } from '@vue/test-utils'
import { createMockApi } from '../../api/mock/index.ts'
import { BadResponseError, type AdminApi } from '../../api/client.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const find = (w: VueWrapper, id: string) => w.find(`[data-testid="${id}"]`)
const input = (w: VueWrapper, id: string) => w.get(`[data-testid="${id}"] input`)
const submit = (w: VueWrapper) => w.get('[data-testid="danger-submit"]')

afterEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = 'mock:instrument-admin', outcome: 'queued' | 'queue_full' = 'queued') {
  const api = createMockApi(() => token)
  const fetch = vi.fn<AdminApi['addMatcherInstrument']>(async (b) => ({
    replayed: false, derived_request_id: 'adm-example', ref: b.ref, action: 'matcher_add', result: 'applied', event_recorded: false,
    matcher: { instance: String(b.instance), instrument_id: String(b.instrument_id), outcome, message: 'mock receipt' },
  }))
  const wired = { ...api, addMatcherInstrument: fetch }
  const { wrapper } = await mountApp('/instruments', { token, api: wired })
  onTestFinished(() => wrapper.unmount())
  await vi.waitFor(() => expect(find(wrapper, 'catalog-public-BTC_USDT').text()).toContain('已在表中'))
  return { w: wrapper, fetch }
}

async function fill(w: VueWrapper, symbol: string, confirmation: string) {
  await find(w, `open-matcher-resend-${symbol}`).trigger('click')
  await input(w, 'field-ref').setValue('INC-42')
  await w.get('[data-testid="field-reason"] textarea').setValue('核对撮合新增合约')
  await input(w, 'danger-confirm-input').setValue(confirmation)
}

it('只读角色只能查看撮合记录，已登记和摘牌的合约不能重发', async () => {
  const { w } = await open('mock:risk-reader')
  expect(find(w, 'open-matcher-BTC_USDT').exists()).toBe(true)
  expect(find(w, 'open-matcher-resend-BTC_USDT').exists()).toBe(false)
})

it('用固定归属和公共合约号重发，错误确认串不能提交', async () => {
  const { w, fetch } = await open()
  expect(find(w, 'open-matcher-resend-REG_USDT').exists()).toBe(false)
  expect(find(w, 'open-matcher-resend-LINK_USDT').exists()).toBe(false)
  await fill(w, 'BTC_USDT', 'BTC_USDT:9')
  expect(w.text()).toContain('后台会核对确认串中的合约名称和编号')
  expect(submit(w).attributes('disabled')).toBeDefined()
  await input(w, 'danger-confirm-input').setValue('BTC_USDT:1')
  await submit(w).trigger('click')
  await vi.waitFor(() => expect(find(w, 'matcher-resend-queued').exists()).toBe(true))
  expect(fetch).toHaveBeenCalledTimes(1)
  expect(fetch.mock.calls[0]?.[0]).toEqual({ instance: 1, instrument_id: 1, confirm: 'BTC_USDT:1', ref: 'INC-42', reason: '核对撮合新增合约' })
  expect(find(w, 'matcher-resend-queued').text()).toContain('已排队')
  expect(find(w, 'danger-result').text()).toContain('adm-')
})

it('公共合约号缺失时手填，结果确认队列已满后另起请求使用新键', async () => {
  const { w, fetch } = await open(undefined, 'queue_full')
  await fill(w, 'AVAX_USDT', 'AVAX_USDT:4294967296')
  await input(w, 'matcher-resend-id').setValue('4294967296')
  expect(submit(w).attributes('disabled')).toBeDefined()
  await input(w, 'matcher-resend-id').setValue('12')
  await input(w, 'danger-confirm-input').setValue('AVAX_USDT:12')
  await submit(w).trigger('click')
  await vi.waitFor(() => expect(find(w, 'matcher-resend-queue_full').exists()).toBe(true))
  expect(find(w, 'matcher-resend-queue_full').text()).toContain('未排队')
  await find(w, 'danger-close').trigger('click')
  await fill(w, 'AVAX_USDT', 'AVAX_USDT:12')
  await input(w, 'matcher-resend-id').setValue('12')
  await input(w, 'danger-confirm-input').setValue('AVAX_USDT:12')
  await submit(w).trigger('click')
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2))
  expect(fetch.mock.calls[0]?.[1].idempotencyKey).toBeTruthy()
  expect(fetch.mock.calls[1]?.[1].idempotencyKey).not.toBe(fetch.mock.calls[0]?.[1].idempotencyKey)
})

it('回执不完整时保留请求，原键重放后才显示已排队', async () => {
  const { w, fetch } = await open()
  fetch.mockRejectedValueOnce(new BadResponseError(200, 'invalid matcher add receipt'))
  await fill(w, 'BTC_USDT', 'BTC_USDT:1')
  await submit(w).trigger('click')
  await vi.waitFor(() => expect(find(w, 'result-bad_response').exists()).toBe(true))
  await vi.waitFor(() => expect(find(w, 'danger-replay').exists()).toBe(true))
  expect(find(w, 'matcher-resend-queued').exists()).toBe(false)
  await find(w, 'danger-replay').trigger('click')
  await vi.waitFor(() => expect(find(w, 'matcher-resend-queued').exists()).toBe(true))
  expect(fetch.mock.calls[1]?.[1].idempotencyKey).toBe(fetch.mock.calls[0]?.[1].idempotencyKey)
  expect(fetch.mock.calls[1]?.[0]).toEqual(fetch.mock.calls[0]?.[0])
})
