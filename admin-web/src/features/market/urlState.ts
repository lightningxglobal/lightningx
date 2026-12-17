import { parseDurationMs } from '../../shared/refresh/parseDuration.ts'
import { DEFAULT_PAGE_SIZE, PAGE_SIZES, isSortKey, type SortDir, type SortKey } from './marketModel.ts'

// 表格状态与 URL 查询参数同步：?q=BTC&sort=quote_volume&dir=desc&page=2&size=50
// 参数非法时各自回退默认；默认值不写进 URL。
export interface TableState {
  q: string
  sort: SortKey
  dir: SortDir
  page: number
  size: number
}

export const DEFAULT_STATE: TableState = { q: '', sort: 'symbol', dir: 'asc', page: 1, size: DEFAULT_PAGE_SIZE }
const MAX_Q = 64

type Query = Record<string, unknown>

function one(v: unknown): string | null {
  const x = Array.isArray(v) ? v[0] : v
  return typeof x === 'string' ? x : null
}

// 页码：只认纯十进制数字串。超过安全整数的大数不经 Number，按位数判断后钳到最大安全整数，
// 由分页回到最后一页；0 或带符号／小数等非法写法回默认。
function parsePage(raw: string | null): number | null {
  if (raw === null || !/^\d+$/.test(raw)) return null
  const digits = raw.replace(/^0+/, '')
  if (digits === '') return null
  const n = parseDurationMs(digits)
  return n !== null ? n : Number.MAX_SAFE_INTEGER
}

export function parseTableState(query: Query): TableState {
  const q = one(query['q'])
  const sort = one(query['sort'])
  const dir = one(query['dir'])
  const pageRaw = one(query['page'])
  const sizeRaw = one(query['size'])
  const page = parsePage(pageRaw)
  const size = parseDurationMs(sizeRaw)
  return {
    q: q !== null && q.length <= MAX_Q ? q : DEFAULT_STATE.q,
    sort: isSortKey(sort) ? sort : DEFAULT_STATE.sort,
    dir: dir === 'asc' || dir === 'desc' ? dir : DEFAULT_STATE.dir,
    page: page !== null && page >= 1 ? page : DEFAULT_STATE.page,
    size: size !== null && (PAGE_SIZES as readonly number[]).includes(size) ? size : DEFAULT_STATE.size,
  }
}

// 把状态写回查询参数：保留不属于表格的其他参数（如 mock 的 scenario），默认值省略。
export function toQuery(state: TableState, base: Query = {}): Record<string, string> {
  const out: Record<string, string> = {}
  for (const [k, v] of Object.entries(base)) {
    if (['q', 'sort', 'dir', 'page', 'size'].includes(k)) continue
    const x = one(v)
    if (x !== null) out[k] = x
  }
  if (state.q !== DEFAULT_STATE.q) out['q'] = state.q
  if (state.sort !== DEFAULT_STATE.sort) out['sort'] = state.sort
  if (state.dir !== DEFAULT_STATE.dir) out['dir'] = state.dir
  if (state.page !== DEFAULT_STATE.page) out['page'] = String(state.page)
  if (state.size !== DEFAULT_STATE.size) out['size'] = String(state.size)
  return out
}
