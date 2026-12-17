import { expect, it } from 'vitest'
import { createAnalyticsMock } from './analytics.ts'
import { isScenario } from './fixtures.ts'

it.each([
  ['analytics-timeout', 'timeout'],
  ['analytics-unreachable', 'unreachable'],
])('advertises %s and returns its distinct member probe failure', async (scenario, reason) => {
  expect(isScenario(scenario)).toBe(true)
  const getStatus = createAnalyticsMock({ scenario, who: () => ({ permissions: new Set(['risk.read']) }) })
  expect(await getStatus()).toMatchObject({
    reachable: false, registration_state: 'registered', member: '', started_at: '', build: '',
    state: 'unavailable', reasons: [reason], rebuilding: false, has_rebuilding: false, sources: [],
    table_rows: {
      position_open: '', position_closed: '', position_daily: '',
      position_progress: '', position_instrument: '', position_revision: '',
    },
  })
})
