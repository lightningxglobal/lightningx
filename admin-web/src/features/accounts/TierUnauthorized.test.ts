import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { en } from '../../shared/i18n/locales/en.ts'
import { mapError } from '../../api/errors.ts'
import { ApiError } from '../../api/client.ts'
import TierResult from './TierResult.vue'
import CatalogResult from '../instruments/CatalogResult.vue'

const refused = (op: 'pinAccountTier' | 'registerInstrument', reason: string) =>
  mapError(new ApiError({ status: 409, errCode: 6006, errMsg: 'r', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'x', data: [{ name: 'reason', value: reason }] }), { operationId: op })
const plug = createI18n({ legacy: false, locale: 'zh-CN', messages: { 'zh-CN': zhCN, en } })

describe('下游认证拒绝（终局）的提示', () => {
  it('等级：reason=unauthorized 提示关闭对话框重新发起（新请求）；别的原因不提示', () => {
    const w = mount(TierResult, { props: { info: refused('pinAccountTier', 'unauthorized') }, global: { plugins: [plug] } })
    expect(w.get('[data-testid="tier-unauthorized-hint"]').text()).toContain('关闭对话框重新发起')
    expect(mount(TierResult, { props: { info: refused('pinAccountTier', 'rejected') }, global: { plugins: [plug] } }).find('[data-testid="tier-unauthorized-hint"]').exists()).toBe(false)
  })
  it('目录：进程内目录不会拒绝凭据（HTTP 目录客户端已移除），unauthorized 不再有专门提示，按未知原因词原样带出', () => {
    const w = mount(CatalogResult, { props: { info: refused('registerInstrument', 'unauthorized') }, global: { plugins: [plug] } })
    expect(w.find('[data-testid="catalog-unauthorized-hint"]').exists()).toBe(false)
    expect(w.text()).toContain('目录给出的原因：unauthorized')
  })
})
