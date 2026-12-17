import { ApiError, BadResponseError, UnreachableError, ERR_AUTH_FAILED, type ApiFactory } from '../client.ts'
import { createAnalyticsMock } from './analytics.ts'
import { createWriteMock } from './writes.ts'
import { createSubsystemMock } from './subsystems.ts'
import { createPositionMock } from './positions.ts'
import { createTierMock } from './tiers.ts'
import { createCatalogMock } from './catalog.ts'
import { createPushMock } from './instrpush.ts'
import { createReadsMock } from './reads.ts'
import { SCENARIO_DATA, stateNormal, isRole, isScenario, whoamiFor, type Scenario } from './fixtures.ts'

function authFailed(): ApiError {
  return new ApiError({
    status: 401,
    errCode: ERR_AUTH_FAILED,
    errMsg: 'authentication failed',
    retry: 'RETRY_NEVER',
    retryAfterMs: '0',
    requestId: MOCK_SENTINEL,
  })
}

// 哨兵：只在 mock 代码里出现，check-dist 据此确认 mock 构建含 mock、生产构建不含（见 scripts/check-dist.mjs）。
export const MOCK_SENTINEL = 'admin-web-mock-build-sentinel-7f3a'
export const SLOW_MS = 1500

// ?scenario=<name> 只在 mock 构建里读、且只读一次（创建 api 时）；本文件不进生产产物。
function readScenario(): Scenario {
  try {
    const v = new URLSearchParams(window.location.search).get('scenario')
    return isScenario(v) ? v : 'normal'
  } catch {
    return 'normal'
  }
}

// mock 实现：按令牌约定（见 fixtures.ts）返回 whoami，state 固定为一个 fixture。
export const createMockApi: ApiFactory = (getToken) => {
  const scenario = readScenario()
  let stateCalls = 0
  function roles(): string[] {
    const t = getToken() ?? ''
    if (t === 'mock:down') throw new UnreachableError()
    if (t === 'mock:bad') throw new BadResponseError(502, 'not JSON')
    const m = /^mock:(.+)$/.exec(t)
    const list = m?.[1]?.split(',') ?? []
    if (list.length === 0 || !list.every(isRole)) throw authFailed()
    return list
  }
  const cancelled = new Set<string>()
  const who = () => {
    const w = whoamiFor(roles())
    return { operator: w.operator, permissions: new Set(w.permissions) }
  }
  const writes = createWriteMock({ scenario, cancelled, who })
  const subsystems = createSubsystemMock({ who })
  const positions = createPositionMock({ scenario, who })
  const tiers = createTierMock({ scenario, who })
  const catalog = createCatalogMock({ scenario, who })
  const push = createPushMock({ scenario, who })
  const reads = createReadsMock({ scenario, who })
  const { noteSystemAccount, ...readMethods } = reads
  return {
    sessionStatus: async () => ({ bootstrap_required: false }),
    signIn: async (_name, password) => {
      if (password !== 'demo-password') throw authFailed()
      return undefined
    },
    signOut: async () => {},
    ...writes,
    getAnalyticsStatus: createAnalyticsMock({ scenario, who }),
    ...readMethods,
    // 开通成功后，读口清单里随之出现该账户
    systemAccountOpen: async (b, o) => {
      const r = await writes.systemAccountOpen(b, o)
      noteSystemAccount(r)
      return r
    },
    ...subsystems,
    ...positions,
    ...tiers,
    ...catalog,
    ...push,
    whoami: async () => whoamiFor(roles()),
    state: async () => {
      roles()
      stateCalls += 1
      if (scenario === 'down' || (scenario === 'flaky' && stateCalls > 1)) throw new UnreachableError()
      if (scenario === '2013') throw authFailed()
      if (scenario === 'slow') await new Promise((r) => setTimeout(r, SLOW_MS))
      const base = structuredClone(SCENARIO_DATA[scenario] ?? stateNormal)
      return cancelled.size === 0 ? base : { ...base, pending: base.pending.filter((p) => !cancelled.has(p.intent_id)) }
    },
  }
}
