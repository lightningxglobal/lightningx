import { onMounted, ref, shallowRef } from 'vue'
import { ApiError } from '../../api/client.ts'
import type { InstrumentsResponse } from '../../api/generated/adminApi.ts'
import { useSessionStore } from '../../stores/session.ts'

// 读取合约目录或资产定义。进入页面读一次，写操作后按需重读。
// 具名状态（not_supported／not_configured…）是 status，不是错误；failed 只表示请求本身失败。
export function useCatalog<T>(read: () => Promise<T>) {
  const session = useSessionStore()
  const data = shallowRef<T | null>(null)
  const loading = ref(true)
  const failed = ref(false)
  let seq = 0

  async function load(): Promise<void> {
    const mine = ++seq
    loading.value = true
    try {
      const r = await read()
      if (mine !== seq) return
      data.value = r
      failed.value = false
    } catch (e) {
      if (mine !== seq) return
      if (e instanceof ApiError) session.handleApiError(e)
      failed.value = true
    } finally {
      if (mine === seq) loading.value = false
    }
  }
  onMounted(() => void load())
  return { data, loading, failed, load }
}
export type CatalogSource = ReturnType<typeof useCatalog<InstrumentsResponse>>
