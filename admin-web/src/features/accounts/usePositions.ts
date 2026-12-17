import { computed, ref, shallowRef } from 'vue'
import { ApiError } from '../../api/client.ts'
import type { AccountPositionRow, AccountPositionsResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { validateNumericId } from '../danger/validate.ts'

// 账户持仓读口（GET /accounts/{account}/positions?group=N，risk.read）。手动读取：账户与风控组由操作员输入，读口没有「账户→组」。
// 读口的具名状态（not_supported／unavailable…）是状态不是错误；没有 risk.read 或请求失败另有状态，表单照常可用。
export type PositionsUi = 'idle' | 'loading' | 'ok' | 'not_supported' | 'unavailable' | 'unauthorized' | 'unknown' | 'not_configured' | 'forbidden' | 'error'

export function usePositions() {
  const session = useSessionStore()
  const account = ref('')
  const group = ref('')
  const status = ref<PositionsUi>('idle')
  const data = shallowRef<AccountPositionsResponse | null>(null)
  // 当前展示的数据是按哪个账户／组读的（输入框之后可能又改了）
  const loadedFor = shallowRef<{ account: string; group: string } | null>(null)
  let seq = 0

  const inputOk = computed(() => validateNumericId(account.value) === null && /^\d{1,6}$/.test(group.value))
  const rows = computed<AccountPositionRow[]>(() => (status.value === 'ok' ? (data.value?.positions ?? []) : []))

  async function load(): Promise<void> {
    if (!inputOk.value) return
    const mine = ++seq
    const a = account.value
    const g = group.value
    if (!session.has('risk.read')) {
      status.value = 'forbidden'
      data.value = null
      loadedFor.value = { account: a, group: g }
      return
    }
    status.value = 'loading'
    try {
      const r = await useApi().getPositions(a, g)
      if (mine !== seq) return
      data.value = r
      loadedFor.value = { account: a, group: g }
      status.value = r.status
    } catch (e) {
      if (mine !== seq) return
      if (e instanceof ApiError) session.handleApiError(e)
      data.value = null
      loadedFor.value = { account: a, group: g }
      status.value = 'error'
    }
  }

  // 表单里的 (账户, 组, 合约) 对应的已读持仓；读不到（没读、读失败、账户或组对不上、没有这个合约）为 undefined。
  function heldFor(a: string, g: string, instrument: string): AccountPositionRow | undefined {
    const l = loadedFor.value
    if (status.value !== 'ok' || !l || l.account !== a || l.group !== g) return undefined
    return rows.value.find((r) => r.instrument === instrument)
  }

  return { account, group, status, data, rows, inputOk, loadedFor, load, heldFor }
}

export type PositionsSource = ReturnType<typeof usePositions>
