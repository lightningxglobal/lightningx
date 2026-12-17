import { enableAutoUnmount, flushPromises } from '@vue/test-utils'
import { afterEach, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from '../../api/client.ts'
import type { AnalyticsStatusResponse, AnalyticsStatusSource } from '../../api/generated/adminApi.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { mountApp } from '../../test-utils.ts'

enableAutoUnmount(afterEach)
afterEach(() => localStorage.clear())

const AT = '2026-12-12T17:01:00+11:00'
const BIG = '9007199254740993123'
const source = {
  group: '1', state: 'healthy', incarnation: '2', checkpoint_seq: BIG,
  rebuild_target_incarnation: '3', rebuild_target_seq: '9007199254740993999',
  ledger_head_seq: '9007199254740994050', lag_seq: '927', checkpoint_event_time: AT,
  lag_seconds: '0', last_batch_at: AT, last_error: { present: true, at: AT, reason: 'ledger_gap' },
  fee_cut: '', coverage_from: '2026-12-12T00:00:00Z', history_reset: { present: true, at: AT, old_open_segments: '0' },
} satisfies AnalyticsStatusSource

const payload: AnalyticsStatusResponse & { extra: string; table_rows: AnalyticsStatusResponse['table_rows'] & { extra: string } } = {
  reachable: true, registration_state: 'awaiting', member: 'analyticsd-test', checked_at: AT, state: 'degraded',
  rebuilding: true, has_rebuilding: true, started_at: '', build: 'test-build', reasons: ['future_reason', 'fee_cut_missing', 'history_unverified'],
  sources: [source, {
    ...source, group: '2', state: 'unavailable', rebuild_target_incarnation: '', rebuild_target_seq: '',
    incarnation: '0', lag_seq: '0', lag_seconds: '', last_error: { present: true, at: AT, reason: 'history_unverified' },
    history_reset: { present: false, at: '', old_open_segments: '' },
  }],
  table_rows: {
    position_open: BIG, position_closed: '0', position_daily: '', position_progress: '2',
    position_instrument: '2', position_revision: '123', extra: 'private-placeholder',
  },
  extra: 'private-placeholder',
}

async function open(getStatus: (signal?: AbortSignal) => AnalyticsStatusResponse | Promise<AnalyticsStatusResponse> = () => payload) {
  const token = 'mock:risk-reader'
  const api = {
    ...createMockApi(() => token),
    getAnalyticsStatus: async (signal?: AbortSignal) => getStatus(signal),
  }
  return mountApp('/analytics', { token, api })
}

function adminError(status: number, errCode: number) {
  return new ApiError({ status, errCode, errMsg: 'private-placeholder', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'req-test' })
}

it('shows member, rebuild position, UTC timestamps and unchanged large counters', async () => {
  const { wrapper } = await open()
  const status = wrapper.get('[data-testid="analytics-summary"]')
  expect(status.text()).toContain('analyticsd-test')
  expect(status.text()).toContain('等待成员续报')
  expect(status.get('[data-testid="analytics-reason-history_unverified"]').attributes('data-severity')).toBe('error')
  expect(status.get('time').text()).toBe('2026-12-12 06:01:00 UTC')
  expect(status.get('[data-testid="analytics-started-at"]').text()).toBe('—')
  const first = wrapper.get('[data-testid="analytics-group-1"]')
  expect(first.get('[data-testid="analytics-rebuild-1"]').text()).toContain(`${BIG} / 9007199254740993999`)
  expect(first.get('[data-testid="analytics-rebuild-1"]').text()).toContain('2 → 3')
  expect(first.get('[data-testid="analytics-lag-seconds-1"]').text()).toContain('0')
  expect(first.get('[data-testid="analytics-state-1"]').text()).toContain('正常')
  expect(first.get('[data-testid="analytics-last-error-1"]').text()).toContain('账本记录有缺口')
  expect(first.find('[data-testid="analytics-fee-cut-missing-1"]').exists()).toBe(true)
  const second = wrapper.get('[data-testid="analytics-group-2"]')
  expect(second.find('[data-testid="analytics-fee-cut-missing-2"]').exists()).toBe(false)
  expect(second.find('[data-testid="analytics-rebuild-2"]').exists()).toBe(false)
  expect(second.get('[data-testid="analytics-lag-seconds-2"]').text()).toBe('—')
  expect(second.text()).not.toContain('重置前未平仓段')
  expect(second.find('[data-testid="analytics-catching-up-2"]').exists()).toBe(false)
  expect(second.get('[data-testid="analytics-status-reason-history_unverified"]').attributes('data-severity')).toBe('error')
  const tables = wrapper.get('[data-testid="analytics-tables"]')
  expect(tables.text()).toContain(BIG)
  expect(tables.text()).toContain('0')
  expect(tables.findAll('dd').map((cell) => cell.text())).toEqual([BIG, '0', '—', '2', '2', '123'])
  expect(wrapper.text()).toContain('未知状态原因')
  expect(wrapper.text()).not.toMatch(/future_reason|private-placeholder/)
  expect(wrapper.get('[data-testid="analytics-page"]').findAll('button')).toHaveLength(1)
})

it('keeps fee-cut warnings dependent on the reported reason and allows refreshing safely', async () => {
  const fetch = vi.fn(() => ({ ...payload, reasons: [] }))
  const { wrapper } = await open(fetch)
  expect(wrapper.find('[data-testid="analytics-fee-cut-missing-1"]').exists()).toBe(false)
  await wrapper.get('[data-testid="analytics-refresh"]').trigger('click')
  await flushPromises()
  expect(fetch).toHaveBeenCalledTimes(2)
})

it.each([
  { error: adminError(404, 1017), message: '当前管理后台版本暂未提供此页面' },
  { error: new BadResponseError(404, 'not JSON'), message: '管理后台状态响应格式异常' },
  { error: adminError(502, 1017), message: '无法读取分析状态' },
  { error: adminError(404, 9001), message: '无法读取分析状态' },
  { error: adminError(403, 2014), message: '没有读取分析状态的权限' },
  { error: new UnreachableError(), message: '无法连接管理后台' },
])('uses the appropriate read-failure message', async ({ error, message }) => {
  const { wrapper } = await open(() => { throw error })
  expect(wrapper.get('[data-testid="analytics-error"]').text()).toContain(message)
  expect(wrapper.text()).not.toContain('private-placeholder')
})

it('reports an HTTP 200 member that lacks the endpoint separately from an old management API or a timeout', async () => {
  const down: AnalyticsStatusResponse = {
    ...payload, reachable: false, member: '', registration_state: 'lost', state: 'unavailable',
    reasons: ['not_supported'], sources: [], rebuilding: false, has_rebuilding: false,
  }
  const getStatus = vi.fn(() => down)
  const { wrapper } = await open(getStatus)
  expect(wrapper.get('[data-testid="analytics-registration"]').text()).toContain('注册租约已过期')
  expect(wrapper.get('[data-testid="analytics-reason-not_supported"]').text()).toContain('分析服务暂未提供状态接口')
  expect(wrapper.find('[data-testid="analytics-error"]').exists()).toBe(false)
  getStatus.mockReturnValue({ ...down, reasons: ['timeout'] })
  await wrapper.get('[data-testid="analytics-refresh"]').trigger('click')
  await flushPromises()
  expect(wrapper.get('[data-testid="analytics-reason-timeout"]').text()).toContain('状态检查超时')
})

it('aborts a refresh when leaving and ignores the late response', async () => {
  let refreshSignal: AbortSignal | undefined
  let resolveRefresh: (value: AnalyticsStatusResponse) => void = () => {}
  const fetch = vi.fn<NonNullable<Parameters<typeof open>[0]>>()
    .mockReturnValueOnce(payload)
    .mockImplementationOnce((signal) => {
      refreshSignal = signal
      return new Promise((resolve) => { resolveRefresh = resolve })
    })
    .mockReturnValue({ ...payload, member: 'reopened' })
  const { wrapper, router } = await open(fetch)
  await wrapper.get('[data-testid="analytics-refresh"]').trigger('click')
  expect(refreshSignal?.aborted).toBe(false)
  expect(wrapper.get('[data-testid="analytics-refresh"]').attributes('disabled')).toBeDefined()
  await router.push('/')
  await flushPromises()
  expect(refreshSignal?.aborted).toBe(true)
  await router.push('/analytics')
  await flushPromises()
  resolveRefresh({ ...payload, member: 'late-answer' })
  await flushPromises()
  const summary = wrapper.get('[data-testid="analytics-summary"]')
  expect(summary.text()).toContain('reopened')
  expect(summary.text()).not.toContain('late-answer')
})

it('keeps unverified history at warning level when no displayed risk group is unavailable', async () => {
  const { wrapper } = await open(() => ({ ...payload, sources: [source] }))
  expect(wrapper.get('[data-testid="analytics-reason-history_unverified"]').attributes('data-severity')).toBe('warn')
})

it('does not surface placeholder objects as history resets or recorded errors', async () => {
  const { wrapper } = await open(() => ({
    ...payload, rebuilding: false, has_rebuilding: true, started_at: AT, sources: [{
      ...source, last_error: { present: false, reason: '', at: '' },
      history_reset: { present: false, at: '', old_open_segments: '' },
    }],
  }))
  const group = wrapper.get('[data-testid="analytics-group-1"]')
  expect(group.find('[data-testid="analytics-last-error-1"]').exists()).toBe(false)
  expect(group.text()).not.toContain('重置前未平仓段')
  expect(wrapper.get('[data-testid="analytics-started-at"]').text()).toBe('2026-12-12 06:01:00 UTC')
})
