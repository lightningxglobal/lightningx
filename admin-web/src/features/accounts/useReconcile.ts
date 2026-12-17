import { computed, onScopeDispose, ref, shallowRef, toValue, watch, type MaybeRefOrGetter } from 'vue'
import { ApiError } from '../../api/client.ts'
import { useApi } from '../../api/index.ts'
import type { ReconcileResponse } from '../../api/generated/adminApi.ts'
import { useSessionStore } from '../../stores/session.ts'
import { validateNumericId } from '../danger/validate.ts'

// 账户标志与用户身份状态的读口：只能经 reconcile（要 risk.read）。account-admin 没有 risk.read：
// 这时不发请求、状态记为 forbidden，界面写「当前角色无权读取（需要 risk.read）」，不阻塞提交（docs/specs/admin-web.md §7.3）。
export type ReconcileStatus = 'idle' | 'forbidden' | 'loading' | 'ok' | 'error'
export type ReconcileLookup = 'user' | 'account'
type Problem = 'accountNotFound' | 'accountHasNoUser' | 'accountReadFailed' | 'accountReadForbidden' | 'identityReadFailed'

const DEBOUNCE_MS = 250

export function useReconcile(target: MaybeRefOrGetter<string>, kind: MaybeRefOrGetter<ReconcileLookup> = 'user') {
  const session = useSessionStore()
  const status = ref<ReconcileStatus>('idle')
  const data = shallowRef<ReconcileResponse | null>(null)
  const at = ref<number | null>(null)
  const problem = ref<Problem | null>(null)
  let seq = 0
  let timer: ReturnType<typeof setTimeout> | undefined

  const validTarget = computed(() => validateNumericId(toValue(target)) === null)
  const needsAccountRead = computed(() => toValue(kind) === 'account' && !session.has('state.read'))
  const canRead = computed(() => session.has('risk.read') && !needsAccountRead.value)
  // 账户数：读不到时为 null（影响说明写「全部账户」）。
  const accountCount = computed(() => (status.value === 'ok' && data.value ? data.value.accounts.length : null))

  function forbid(): void {
    status.value = 'forbidden'
    problem.value = needsAccountRead.value && session.has('risk.read') ? 'accountReadForbidden' : null
  }

  async function load(): Promise<void> {
    clearTimeout(timer)
    let user = toValue(target)
    const accountLookup = toValue(kind) === 'account'
    const mine = ++seq
    data.value = null
    problem.value = null
    if (!canRead.value) {
      forbid()
      return
    }
    if (validateNumericId(user) !== null) {
      status.value = 'idle'
      data.value = null
      return
    }
    status.value = 'loading'
    let readingAccount = accountLookup
    try {
      if (readingAccount) {
        const account = await useApi().getAccount(user)
        if (mine !== seq) return
        if (account.status !== 'ok' || account.account !== user || !account.user_id || validateNumericId(account.user_id) !== null) {
          problem.value = account.status === 'ok' && account.account === user && !account.user_id ? 'accountHasNoUser' : 'accountReadFailed'
          status.value = 'error'
          return
        }
        user = account.user_id
        readingAccount = false
      }
      const r = await useApi().reconcile(user)
      if (mine !== seq) return
      if (accountLookup && r.user !== user) {
        problem.value = 'identityReadFailed'
        status.value = 'error'
        return
      }
      data.value = r
      at.value = Date.now()
      status.value = 'ok'
    } catch (e) {
      if (mine !== seq) return
      if (e instanceof ApiError) session.handleApiError(e)
      const forbidden = e instanceof ApiError && e.errCode === 2014
      const accountMissing = e instanceof ApiError && e.errCode === 1001 && e.errMsg.startsWith('account_not_found')
      problem.value = readingAccount
        ? (forbidden ? 'accountReadForbidden' : accountMissing ? 'accountNotFound' : 'accountReadFailed')
        : 'identityReadFailed'
      status.value = forbidden ? 'forbidden' : 'error'
    }
  }

  watch(
    [() => toValue(target), () => toValue(kind), canRead],
    () => {
      clearTimeout(timer)
      seq += 1
      data.value = null
      problem.value = null
      // 没有 risk.read：不发请求，无论填没填用户号都写明原因。
      if (!canRead.value) {
        forbid()
        return
      }
      if (!validTarget.value) {
        status.value = 'idle'
        return
      }
      status.value = 'loading'
      timer = setTimeout(() => void load(), DEBOUNCE_MS)
    },
    { immediate: true },
  )
  onScopeDispose(() => {
    clearTimeout(timer)
    seq += 1
  })

  return { status, data, at, accountCount, problem, load }
}
