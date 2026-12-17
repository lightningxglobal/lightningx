import { expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { mountApp } from '../../test-utils.ts'

it('unlocks the KYC form after an explicit failed receipt', async () => {
  const m = await mountApp('/accounts', { token: 'mock:account-admin' })
  try {
    const fetcher = vi.fn()
      .mockResolvedValueOnce(Response.json({ user_id: '42', kyc_level: 1 }))
      .mockResolvedValueOnce(Response.json({ operation_id: 'op', result: 'failed' }, { status: 409 }))
    vi.stubGlobal('fetch', fetcher)
    const field = m.wrapper.get('[data-testid="account-user-id"]')
    await field.setValue('42')
    await m.wrapper.get('[data-testid="account-query"]').trigger('click')
    await flushPromises()
    const kyc = m.wrapper.get('[data-testid="kyc-write"]')
    await kyc.get('input[maxlength="512"]').setValue('review')
    await kyc.get('input[type="password"]').setValue('123456')
    await kyc.get('button').trigger('click')
    await flushPromises()
    expect(fetcher).toHaveBeenCalledTimes(2)
    expect(field.element.closest('fieldset')?.disabled).toBe(false)
  } finally {
    vi.unstubAllGlobals()
    m.wrapper.unmount()
  }
})
