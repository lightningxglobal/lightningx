// 开发用模拟后端的通用外壳：把 window.fetch 包一层，按「已注册的路由组」决定哪些请求由模拟处理器应答，其余原样放行。
// 各功能包用 registerMockRoute 注册自己的路径与处理器（账户包见 accountMock.ts）；本文件不认识任何具体业务。
// 只给开发服务器用：注册方自己要在生产构建里被摇掉（`import.meta.env.DEV` 守卫）。状态由处理器自己放内存，不写任何存储。

export interface MockReply { status: number; body: unknown; headers?: Record<string, string> }

export interface MockRequest {
  method: string
  /** 不含查询串的路径，如 /api/v1/auth/login。 */
  path: string
  query: URLSearchParams
  headers: Headers
  /** 请求体（JSON 对象）；没有体就是 {}。 */
  body: Record<string, unknown>
}

export interface MockRoute {
  /** 注册名：同名再注册会先摘掉旧的。 */
  name: string
  /** method 是请求方法（大写）；只想截某个方法时看它，不匹配的请求原样放行。 */
  match: (path: string, method: string) => boolean
  /** 返回 null 表示「这组路由里没有这条」，外壳回 404/1017（与真后端没开这项能力时一致）。 */
  handle: (req: MockRequest) => MockReply | null
  /** 模拟网络耗时（毫秒），让等待态看得见；测试传 0。 */
  delayMs: number
}

let routes: MockRoute[] = []
let wrapped: typeof fetch | null = null
let real: typeof fetch | null = null
const listeners = new Set<() => void>()

const notFound = (): MockReply => ({
  status: 404,
  body: { err_code: 1017, err_msg: '本部署没有这条路由', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'mock-404', data: null },
})
const badJson = (): MockReply => ({
  status: 422,
  body: { err_code: 1001, err_msg: '请求体不是合法 JSON', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'mock-422', data: null },
})

const respond = (r: MockReply): Response => new Response(JSON.stringify(r.body), { status: r.status, headers: { 'Content-Type': 'application/json', ...r.headers } })

function ensureInstalled(): void {
  if (wrapped !== null && window.fetch === wrapped) return // 别处（测试替身）换掉了 fetch：重新包一层
  const base = window.fetch.bind(window)
  real = base
  wrapped = async (input, init) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.pathname + input.search : input.url
    const [path = '', search = ''] = url.split('?')
    const method = (init?.method ?? (typeof input === 'object' && !(input instanceof URL) ? input.method : 'GET')).toUpperCase()
    const route = routes.find((r) => r.match(path, method))
    if (route === undefined) return base(input, init)
    if (route.delayMs > 0) await new Promise((resolve) => setTimeout(resolve, route.delayMs))
    let body: Record<string, unknown> = {}
    if (typeof init?.body === 'string' && init.body !== '') {
      try {
        const parsed: unknown = JSON.parse(init.body)
        if (typeof parsed === 'object' && parsed !== null) body = parsed as Record<string, unknown>
      } catch {
        return respond(badJson())
      }
    }
    const reply = route.handle({ method: init?.method ?? 'GET', path, query: new URLSearchParams(search), headers: new Headers(init?.headers), body }) ?? notFound()
    for (const l of listeners) l()
    return respond(reply)
  }
  window.fetch = wrapped
}

function uninstallIfIdle(): void {
  if (routes.length > 0 || wrapped === null) return
  if (window.fetch === wrapped && real !== null) window.fetch = real
  wrapped = null
  real = null
}

/** 注册一组模拟路由，返回摘除函数。 */
export function registerMockRoute(route: MockRoute): () => void {
  routes = routes.filter((r) => r.name !== route.name)
  routes.push(route)
  ensureInstalled()
  return () => {
    routes = routes.filter((r) => r !== route)
    uninstallIfIdle()
  }
}

/** 处理器处理过一次请求后通知（模拟信箱据此刷新）。 */
export function subscribeMockFetch(fn: () => void): () => void {
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}
