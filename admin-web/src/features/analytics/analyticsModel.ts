import { ApiError, BadResponseError, UnreachableError } from '../../api/client.ts'
import type { AnalyticsStatusResponse, AnalyticsStatusSource } from '../../api/generated/adminApi.ts'
import type { PillStatus } from '../../shared/ui/StatusPill.vue'

export const STATE_PILLS = {
  healthy: 'healthy',
  degraded: 'stale',
  unavailable: 'unhealthy',
} as const satisfies Record<AnalyticsStatusResponse['state'], PillStatus>

export const REGISTRATION_PILLS = {
  registered: 'healthy',
  awaiting: 'neutral',
  lost: 'stale',
  unregistered: 'not_wired',
} as const satisfies Record<AnalyticsStatusResponse['registration_state'], PillStatus>

export const REASON_SEVERITIES = {
  ledger_gap: 'critical',
  seq_discontinuity: 'critical',
  ledger_fork: 'critical',
  rebuild_required: 'critical',
  ledger_db_unavailable: 'error',
  userdata_db_unavailable: 'error',
  config_invalid: 'error',
  history_unverified: 'warn',
  fee_cut_missing: 'warn',
  unregistered: 'neutral',
  unauthorized: 'error',
  not_supported: 'neutral',
  timeout: 'error',
  unreachable: 'error',
  upstream_unavailable: 'error',
  invalid_response: 'error',
  busy: 'warn',
  other: 'warn',
} as const

type Reason = keyof typeof REASON_SEVERITIES
export function reasonKey(value: string): Reason {
  return Object.hasOwn(REASON_SEVERITIES, value) ? value as Reason : 'other'
}

export function reasonSeverity(reason: Reason, state?: AnalyticsStatusSource['state']) {
  return reason === 'history_unverified' && state === 'unavailable' ? 'error' : REASON_SEVERITIES[reason]
}

export function feeCutMissing(source: AnalyticsStatusSource, reported: boolean): boolean {
  return reported && source.incarnation !== '' && source.incarnation !== '0' && source.fee_cut === ''
}

export const READ_ERROR_KEYS = ['old_backend', 'forbidden', 'unreachable', 'bad_response', 'generic'] as const

export function readError(error: unknown): (typeof READ_ERROR_KEYS)[number] {
  if (error instanceof ApiError) {
    if (error.status === 404 && error.errCode === 1017) return 'old_backend'
    if (error.status === 403) return 'forbidden'
  }
  if (error instanceof BadResponseError) return 'bad_response'
  if (error instanceof UnreachableError) return 'unreachable'
  return 'generic'
}
