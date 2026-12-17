import { afterEach, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createAppI18n } from '../../shared/i18n/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import CatalogEditor from './CatalogEditor.vue'

afterEach(() => vi.unstubAllGlobals())
it.each([400, 401, 409, 503])('handles %i without creating a replacement operation', async (status) => {
  const pinia = createPinia()
  setActivePinia(pinia)
  const session = useSessionStore()
  session.whoami = { operator: 'alice', permissions: ['instrument.asset.register'], roles: [], features: [], source: 'iam', source_restricted: false }
  const f = vi.fn().mockResolvedValueOnce(new Response(JSON.stringify({ err_code: status === 401 ? 2013 : 1001, err_msg: 'test' }), { status }))
  vi.stubGlobal('fetch', f)
  const w = mount(CatalogEditor, { props: { writable: true, snapshot: { assets: [], instruments: [], version: 1 } }, global: { plugins: [pinia, createAppI18n()] } })
  try {
    await w.get('[data-testid=edit-newAsset]').trigger('click')
    await w.get('textarea').setValue('{"code":"TEST"}')
    const fields = w.findAll('input')
    await fields[0]!.setValue('reason')
    await fields[1]!.setValue('TEST')
    await fields[2]!.setValue('123456')
    await w.get('form').trigger('submit')
    await flushPromises()
    expect(f).toHaveBeenCalledOnce()
    if (status === 400) expect(w.get('textarea').attributes('disabled')).toBeUndefined()
    if (status === 401) expect(session.authenticated).toBe(false)
    if (status === 409) expect(w.find('form').exists()).toBe(false)
    if (status === 503) {
      f.mockResolvedValueOnce(new Response(JSON.stringify({ result: 'applied', receipt: { version: 2 }, operation_id: 'result' })))
      await w.get('form').trigger('submit')
      await flushPromises()
      expect(f.mock.calls[1]![1].method).toBe('GET')
      expect(f.mock.calls[1]![1].headers['Idempotency-Key']).toBe(f.mock.calls[0]![1].headers['Idempotency-Key'])
      expect(w.find('form').exists()).toBe(false)
    }
  } finally { w.unmount() }
})
