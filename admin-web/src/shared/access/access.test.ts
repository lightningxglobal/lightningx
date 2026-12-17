import { afterEach, describe, expect, it } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent, h, nextTick, ref } from 'vue'
import type { AdminApi } from '../../api/client.ts'
import { setApi } from '../../api/index.ts'
import { whoamiFor } from '../../api/mock/fixtures.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { createAppI18n } from '../i18n/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { baseApi } from '../../test-utils.ts'
import ReadOnlyNotice from './ReadOnlyNotice.vue'
import TierBadge from './TierBadge.vue'
import WriteOnly from './WriteOnly.vue'
import { useFeatureTier } from './useFeatureTier.ts'

afterEach(() => {
  document.body.innerHTML = ''
})

async function login(token: string, api?: AdminApi) {
  const pinia = createPinia()
  setActivePinia(pinia)
  const session = useSessionStore()
  setApi(api ?? createMockApi(() => session.loginName))
  await session.login(token, 'demo-password')
  return { pinia, session, i18n: createAppI18n() }
}

const writeBtn = () => h('button', { 'data-testid': 'w' }, '写')

describe('WriteOnly', () => {
  function mountWith(pinia: ReturnType<typeof createPinia>, i18n: ReturnType<typeof createAppI18n>, props: Record<string, unknown>) {
    return mount(WriteOnly, { props: { feature: 'trade.stop', ...props }, slots: { default: writeBtn }, global: { plugins: [pinia, i18n] } })
  }

  it('write 档：渲染写控件，没有只读提示', async () => {
    const { pinia, i18n } = await login('mock:emergency-stopper')
    const w = mountWith(pinia, i18n, {})
    expect(w.find('[data-testid="w"]').exists()).toBe(true)
    expect(w.find('[data-testid="read-only-notice"]').exists()).toBe(false)
  })

  it('read 档：不渲染写控件，显示「只读」提示条', async () => {
    const { pinia, i18n } = await login('mock:risk-reader')
    const w = mountWith(pinia, i18n, { feature: 'risk.view' })
    expect(w.find('[data-testid="w"]').exists()).toBe(false)
    expect(w.find('[data-testid="read-only-notice"]').text()).toContain('当前角色对本功能只有只读权限，写操作已隐藏')
  })

  it('read 档 + notice=false：不渲染、不提示；mode=disable：渲染在 disabled 的 fieldset 里并提示', async () => {
    const { pinia, i18n } = await login('mock:risk-reader')
    const quiet = mountWith(pinia, i18n, { feature: 'risk.view', notice: false })
    expect(quiet.html()).not.toContain('data-testid="w"')
    expect(quiet.find('[data-testid="read-only-notice"]').exists()).toBe(false)
    const dis = mountWith(pinia, i18n, { feature: 'risk.view', mode: 'disable' })
    expect(dis.find('fieldset[disabled] [data-testid="w"]').exists()).toBe(true)
    expect(dis.find('[data-testid="read-only-notice"]').exists()).toBe(true)
  })

  it('none 档（已隐藏）与未知功能项：什么都不渲染', async () => {
    const { pinia, i18n } = await login('mock:risk-reader')
    for (const f of ['trade.stop', 'no.such']) {
      const w = mountWith(pinia, i18n, { feature: f, mode: 'disable' })
      expect(w.find('[data-testid="w"]').exists()).toBe(false)
      expect(w.find('[data-testid="read-only-notice"]').exists()).toBe(false)
    }
  })

  it('会话中档位被降级（whoami 重新拉取）后写控件立即消失', async () => {
    let roles = ['emergency-stopper']
    const { pinia, i18n, session } = await login('x', { ...baseApi, whoami: async () => ({ ...whoamiFor(roles), operator: 'same-user' }) })
    const w = mountWith(pinia, i18n, {})
    expect(w.find('[data-testid="w"]').exists()).toBe(true)
    roles = ['risk-reader']
    await session.refreshWhoami()
    await nextTick()
    expect(w.find('[data-testid="w"]').exists()).toBe(false)
  })
})

describe('useFeatureTier / TierBadge / ReadOnlyNotice', () => {
  it('useFeatureTier 随会话与入参变化', async () => {
    const { pinia } = await login('mock:risk-reader,resumer')
    const id = ref('risk.view')
    const C = defineComponent({
      setup() {
        const r = useFeatureTier(id)
        return () => h('i', `${r.tier.value}|${r.canRead.value}|${r.canWrite.value}`)
      },
    })
    const w = mount(C, { global: { plugins: [pinia] } })
    expect(w.text()).toBe('read|true|false')
    id.value = 'trade.resume'
    await flushPromises()
    expect(w.text()).toBe('write|true|true')
  })

  it('TierBadge：图标＋文字，三档文案', async () => {
    const { i18n } = await login('mock:resumer')
    for (const [tier, text] of [['none', '已隐藏'], ['read', '只读'], ['write', '可写']] as const) {
      const w = mount(TierBadge, { props: { tier }, global: { plugins: [i18n] } })
      expect(w.text()).toBe(text)
      expect(w.find('svg').exists()).toBe(true)
      expect(w.attributes('data-tier')).toBe(tier)
    }
  })

  it('ReadOnlyNotice 文案', async () => {
    const { i18n } = await login('mock:resumer')
    expect(mount(ReadOnlyNotice, { global: { plugins: [i18n] } }).text()).toContain('只读提示')
  })
})
