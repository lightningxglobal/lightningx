import { computed, ref, shallowRef } from 'vue'
import { ApiError } from '../../api/client.ts'
import type { AccountTierResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { validateNumericId } from '../danger/validate.ts'

// 账户等级读口（GET /accounts/{account}/tier，risk.read）。手动读取：账户号由操作员输入。
// 读口的具名状态（not_supported／unavailable…）是状态不是错误；没有 risk.read、账户不存在或请求失败另有状态。
// 等级值全是十进制整数字符串，原样保存与显示，不经 Number／parseFloat／parseInt／一元 +。
export type TierUi = 'idle' | 'loading' | 'forbidden' | 'notFound' | 'error' | AccountTierResponse['status']

export function useTier() {
  const session = useSessionStore()
  const account = ref('')
  const status = ref<TierUi>('idle')
  const data = shallowRef<AccountTierResponse | null>(null)
  // 当前展示的数据是按哪个账户读的（输入框之后可能又改了）
  const loadedFor = ref('')
  let seq = 0

  const inputOk = computed(() => validateNumericId(account.value) === null)

  async function load(): Promise<void> {
    if (!inputOk.value) return
    const mine = ++seq
    const a = account.value
    loadedFor.value = a
    if (!session.has('risk.read')) {
      status.value = 'forbidden'
      data.value = null
      return
    }
    status.value = 'loading'
    try {
      const r = await useApi().getAccountTier(a)
      if (mine !== seq) return
      data.value = r
      status.value = r.status
    } catch (e) {
      if (mine !== seq) return
      data.value = null
      if (e instanceof ApiError) {
        session.handleApiError(e)
        status.value = e.errCode === 1001 ? 'notFound' : 'error'
      } else status.value = 'error'
    }
  }

  // 写有了结果之后重读：按已展示的那个账户读，输入框里的改动不算。
  async function reload(): Promise<void> {
    if (loadedFor.value === '') return
    account.value = loadedFor.value
    await load()
  }

  const setAccount = (v: string): void => {
    account.value = v
  }

  return { account, setAccount, status, data, inputOk, loadedFor, load, reload }
}

export type TierSource = ReturnType<typeof useTier>
