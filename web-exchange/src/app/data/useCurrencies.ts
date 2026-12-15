// 币种目录（GET market/currency）：进页面取一次，缓存在内存里（一次页面生命周期内目录不变），多处共用；不轮询。
// 读失败不阻断页面：status 是 off（本环境没有这个接口：不在公共行情网关上，404/1017）或 error（9001 会按 retry_after_ms 退避自己重试），
// 调用方在没有目录时退回自己的缺省（只是少一点信息）。开发服务器里带 ?mock-market=1 用模拟目录。
// 放在 app/ 是因为多个功能包要读（功能包之间不许互相引用）。
import { useEffect, useSyncExternalStore } from 'react'
import { getCurrencies, scaleOf, type Currency } from '../../api/currency'
import { backoffAsk, backoffMs } from '../../features/market/backoff'
import { MOCK_MARKET, mockCurrencies } from '../../features/market/marketMock'
import { isNotEnabled, withCapability } from '../../shared/errors/capability'

export type CurrencyCatalog =
  | { status: 'loading' | 'off' | 'error' }
  | { status: 'ready'; list: readonly Currency[] }

const SIMULATED = import.meta.env.DEV && MOCK_MARKET
const RETRIES = 5

let state: CurrencyCatalog = { status: 'loading' }
let started = false
let retries = 0
const listeners = new Set<() => void>()
const set = (s: CurrencyCatalog) => { state = s; for (const l of listeners) l() }

function load(): void {
  const call = SIMULATED ? mockCurrencies : getCurrencies
  withCapability('public-market', call).then(
    (list) => { retries = 0; set({ status: 'ready', list }) },
    (e: unknown) => {
      if (isNotEnabled(e)) { set({ status: 'off' }); return }
      set({ status: 'error' })
      const ask = backoffAsk(e)
      if (ask !== null && retries < RETRIES) {
        setTimeout(load, backoffMs(ask, retries))
        retries++
      }
    },
  )
}

/** 币种目录的当前状态；第一次有人用时才去取。 */
export function useCurrencies(): CurrencyCatalog {
  useEffect(() => {
    if (started) return
    started = true
    load()
  }, [])
  return useSyncExternalStore((fn) => { listeners.add(fn); return () => { listeners.delete(fn) } }, () => state, () => state)
}

/** 某个资产代码的金额小数位数；目录没到或没有这个资产返回 null（调用方用自己的缺省）。 */
export function useAssetScale(code: string): number | null {
  const c = useCurrencies()
  return c.status === 'ready' ? scaleOf(c.list, code) : null
}

/** 测试用。 */
export function resetCurrenciesForTest(): void {
  state = { status: 'loading' }
  started = false
  retries = 0
  listeners.clear()
}
