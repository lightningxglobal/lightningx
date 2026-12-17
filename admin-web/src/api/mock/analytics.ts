import { ApiError, ERR_FORBIDDEN, type AdminApi } from '../client.ts'
import type { AnalyticsStatusResponse, AnalyticsStatusSource } from '../generated/adminApi.ts'

export const ANALYTICS_SCENARIOS = [
  'analytics-lagging', 'analytics-gap', 'analytics-rebuilding', 'analytics-source-down',
  'analytics-awaiting', 'analytics-lost', 'analytics-unregistered', 'analytics-timeout', 'analytics-unreachable',
  'analytics-upstream-401', 'analytics-upstream-403', 'analytics-upstream-404', 'analytics-old-backend',
] as const
export type AnalyticsScenario = (typeof ANALYTICS_SCENARIOS)[number]

const AT = '2026-12-12T06:01:00Z'
const source: AnalyticsStatusSource = {
  group: '1', state: 'healthy', incarnation: '2', checkpoint_seq: '1100', rebuild_target_incarnation: '',
  rebuild_target_seq: '', ledger_head_seq: '1100', lag_seq: '0', checkpoint_event_time: AT, lag_seconds: '0',
  last_batch_at: AT, last_error: { present: false, reason: '', at: '' }, fee_cut: '100', coverage_from: '2026-12-12T00:00:00Z', history_reset: { present: false, at: '', old_open_segments: '' },
}
const tableRows: AnalyticsStatusResponse['table_rows'] = {
  position_open: '17', position_closed: '89', position_daily: '40',
  position_progress: '1', position_instrument: '2', position_revision: '31',
}

function inaccessible(reason: string, registration: AnalyticsStatusResponse['registration_state'] = 'registered'): AnalyticsStatusResponse {
  return {
    reachable: false, registration_state: registration, member: '', checked_at: AT, state: 'unavailable',
    reasons: [reason], has_rebuilding: false, rebuilding: false, started_at: '', build: '', sources: [],
    table_rows: {
      position_open: '', position_closed: '', position_daily: '',
      position_progress: '', position_instrument: '', position_revision: '',
    },
  }
}

function mockStatus(scenario: string): AnalyticsStatusResponse {
  switch (scenario) {
    case 'analytics-unregistered': return inaccessible('unregistered', 'unregistered')
    case 'analytics-timeout': return inaccessible('timeout')
    case 'analytics-unreachable': return inaccessible('unreachable')
    case 'analytics-upstream-401':
    case 'analytics-upstream-403': return inaccessible('unauthorized')
    case 'analytics-upstream-404': return inaccessible('not_supported')
  }
  const result: AnalyticsStatusResponse = {
    reachable: true, registration_state: 'registered', member: 'analyticsd-mock', checked_at: AT, state: 'healthy',
    reasons: [], has_rebuilding: true, rebuilding: false, started_at: '2026-12-12T05:55:00Z', build: 'mock-analytics',
    sources: [{ ...source }], table_rows: { ...tableRows },
  }
  switch (scenario) {
    case 'analytics-awaiting': result.registration_state = 'awaiting'; break
    case 'analytics-lost': result.registration_state = 'lost'; break
    case 'analytics-gap':
      result.state = 'unavailable'
      result.reasons = ['ledger_gap']
      result.sources = [{ ...source, state: 'unavailable', last_error: { present: true, reason: 'ledger_gap', at: AT } }]
      break
    case 'analytics-source-down':
      result.state = 'degraded'
      result.reasons = ['ledger_db_unavailable']
      result.sources.push({ ...source, group: '2', state: 'unavailable', ledger_head_seq: '', lag_seq: '', lag_seconds: '' })
      break
    case 'analytics-lagging':
      result.sources = [{ ...source, checkpoint_seq: '500', lag_seq: '600', lag_seconds: '10' }]
      break
    case 'analytics-rebuilding':
      result.rebuilding = true
      result.sources = [{ ...source, checkpoint_seq: '500', lag_seq: '600', lag_seconds: '10', rebuild_target_incarnation: '3', rebuild_target_seq: '1000' }]
      break
  }
  return result
}

export function createAnalyticsMock(deps: {
  scenario: string
  who: () => { permissions: ReadonlySet<string> }
}): AdminApi['getAnalyticsStatus'] {
  return async () => {
    if (!deps.who().permissions.has('risk.read')) {
      throw new ApiError({ status: 403, errCode: ERR_FORBIDDEN, errMsg: 'permission denied', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'mock-analytics' })
    }
    if (deps.scenario === 'analytics-old-backend') {
      throw new ApiError({ status: 404, errCode: 1017, errMsg: 'not found', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'mock-analytics' })
    }
    return mockStatus(deps.scenario)
  }
}
