import { computed, ref, shallowRef } from 'vue'
import { ApiError, type PageQuery } from '../../api/client.ts'
import type { ReadListResponse } from '../../api/generated/adminApi.ts'
import { useSessionStore } from '../../stores/session.ts'
import type { Row } from './cell.ts'

// 一个列表读口（风控四口、待结案资金请求、系统账户清单）：具名状态（not_supported 等）是状态不是错误；
// 没有所需权限不发请求；请求失败是 error，不影响页面其余部分。分页口用 more() 续取并追加。
export type ReadUi = 'idle' | 'loading' | 'ok' | ReadListResponse['status'] | 'forbidden' | 'error'

export interface ReadListOpts {
  perm: string
  fetch: (page: PageQuery, signal?: AbortSignal) => Promise<ReadListResponse>
}

export function useReadList(o: ReadListOpts) {
  const session = useSessionStore()
  const status = ref<ReadUi>('idle')
  const rows = shallowRef<Row[]>([])
  const meta = shallowRef<Omit<ReadListResponse, 'items'> | null>(null)
  const nextCursor = ref('')
  const moreBusy = ref(false)
  let seq = 0

  const reason = computed(() => meta.value?.unavailable ?? '')

  async function load(): Promise<void> {
    const mine = ++seq
    if (!session.has(o.perm)) {
      status.value = 'forbidden'
      rows.value = []
      return
    }
    status.value = 'loading'
    try {
      const r = await o.fetch({})
      if (mine !== seq) return
      const { items, ...rest } = r
      meta.value = rest
      rows.value = r.status === 'ok' ? (items ?? []) : []
      nextCursor.value = r.status === 'ok' ? (r.next_cursor ?? '') : ''
      status.value = r.status
    } catch (e) {
      if (mine !== seq) return
      if (e instanceof ApiError) session.handleApiError(e)
      rows.value = []
      status.value = 'error'
    }
  }

  async function more(): Promise<void> {
    if (nextCursor.value === '' || moreBusy.value || status.value !== 'ok') return
    const mine = seq
    moreBusy.value = true
    try {
      const r = await o.fetch({ cursor: nextCursor.value })
      if (mine !== seq) return
      rows.value = [...rows.value, ...(r.items ?? [])]
      nextCursor.value = r.next_cursor ?? ''
    } catch (e) {
      if (mine !== seq) return
      if (e instanceof ApiError) session.handleApiError(e)
      status.value = 'error'
    } finally {
      moreBusy.value = false
    }
  }

  return { status, rows, meta, reason, nextCursor, moreBusy, load, more }
}

export type ReadList = ReturnType<typeof useReadList>
