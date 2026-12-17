import { watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { validateInstrument } from './validate.ts'

// 从别的页面带合约跳进来（如下币引导的「设为只许平仓」「设摘牌结算价」链接）：?open=<操作>&instrument=<合约名>。
// 只预填并打开对应表单，**不提交**（仍要填引用、原因、键入确认）；读完立刻清掉查询，刷新页面不会再开。
// handle 返回 false＝这个操作员没有写权限等，什么都不打开。
export function useQueryPrefill(handle: (open: string, instrument: string) => boolean): void {
  const route = useRoute()
  const router = useRouter()
  watch(() => [route.query['open'],route.query['instrument']], () => {
    const one = (v: unknown): string => (typeof v === 'string' ? v : '')
    const open = one(route.query['open'])
    const instrument = one(route.query['instrument'])
    if (open === '') return
    if (!instrument || validateInstrument(instrument) === null) handle(open, instrument)
    void router.replace({ path: route.path, query: {} })
  }, { immediate:true })
}
