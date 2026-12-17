import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises } from '@vue/test-utils'
import { createMockApi } from '../api/mock/index.ts'
import { mountApp } from '../test-utils.ts'

enableAutoUnmount(afterEach)
afterEach(() => { localStorage.clear() })
describe('authorized entity navigation', () => {
  it('loads the exact account when a link opens and when it changes on the same page', async () => {
    const api = createMockApi(() => 'mock:super-admin')
    const read = vi.spyOn(api,'getAccount')
    const { router } = await mountApp('/accounts/18446744073709551615', { token:'mock:super-admin',api })
    await vi.waitFor(() => expect(read).toHaveBeenCalledWith('18446744073709551615'))
    await router.push('/accounts/9007199254740993')
    await vi.waitFor(() => expect(read).toHaveBeenCalledWith('9007199254740993'))
  })
  it('finds market symbols, exact IDs and permitted actions and can forget saved destinations', async () => {
    const { router,wrapper } = await mountApp('/market',{token:'mock:super-admin'})
    async function search(term: string) {
      const field = document.querySelector<HTMLInputElement>('[role="dialog"] [role="combobox"]')!
      field.value = term
      field.dispatchEvent(new Event('input',{bubbles:true}))
      await flushPromises()
      return document.querySelector('[role="listbox"]')?.textContent ?? ''
    }
    await wrapper.get('[data-testid="command-palette-button"]').trigger('click')
    expect(await search('18446744073709551615')).toContain('/accounts/18446744073709551615')
    expect(await search('18446744073709551615')).not.toContain('/users/')
    expect(await search('BTC_USDT')).toContain('/market/BTC_USDT')
    expect(await search('暂停')).toContain('暂停')
    document.querySelector<HTMLButtonElement>('[data-testid="favorite-place"]')!.click()
    await flushPromises()
    expect(await search('')).toContain('收藏')
    document.querySelector<HTMLElement>('[role="dialog"]')!.dispatchEvent(new KeyboardEvent('keydown',{ key:'Escape',bubbles:true }))
    await flushPromises()
    await wrapper.get('[data-testid="operator-menu-button"]').trigger('click')
    await wrapper.get('[data-testid="clear-places"]').trigger('click')
    expect(localStorage.getItem('admin-web.places.mock-super-admin')).toBe('{"recent":[],"favorites":[]}')
    expect(router.currentRoute.value.path).toBe('/market')
  })
  it('keeps user and intent links behind their own read permissions', async () => {
    const { router } = await mountApp('/users/9007199254740993',{ token:'mock:account-admin' })
    expect(router.currentRoute.value.name).toBe('forbidden')
    await router.push('/pending/adm-example-g1')
    expect(router.currentRoute.value.name).toBe('forbidden')
  })
  it('opens a same-page price action without submitting a write', async () => {
    const api = createMockApi(() => 'mock:super-admin')
    const send = vi.spyOn(api,'overrideMark')
    const { router,wrapper } = await mountApp('/pricing',{token:'mock:super-admin',api})
    await router.push('/pricing?open=overrideMark')
    await flushPromises()
    expect(wrapper.find('[data-testid="danger-confirm-input"]').exists()).toBe(true)
    expect(send).not.toHaveBeenCalled()
  })
})
