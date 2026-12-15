// 没开的能力（规划 7.4）。判定方式：**不探测，看首次调用的应答**——
//   REST 路由不存在 → 404/1017；订阅不存在的频道 → 错误帧 1004；K 线不支持的周期 → 422/1001（只隐藏 4 小时与 1 天）。
// 对应区块显示「本环境未开启此功能」（UnavailableState），不显示为报错，也不影响同页其他区块。
//
// **1017 不只表示路由不存在**：按编号查不到委托、这个网关上没有这个账户的账户数据，也回 404/1017
// （docs/web-api/account.md）。所以：
//   - isNotEnabled / withCapability / useRemote 的 capability 只用在集合／路由级的调用上（取余额、取账本列表、划转…），
//     绝不用在「按编号查一个对象」的调用上；
//   - 「账户数据缺失」与「能力没开」从应答上**分不开**——两种情况界面都显示「本环境未开启此功能」，
//     这是已知的局限，不要在上面再做推断。
// 判定结果按能力记在内存里（一次页面生命周期内部署不会变）：同一能力的别的区块不用再撞一次 404。
import { useSyncExternalStore } from 'react'
import { ApiError } from '../../api/client'
import type { WsFrame } from '../../api/types'

/** 接口合同里的 x-requires，外加「公共行情网关在不在」（第 5 节的部署前提）。 */
export const CAPABILITIES = ['accounts', 'risk-params', 'user-command', 'test-coins', 'ledger', 'email-verification', 'account-security', 'email-change', 'api-keys', 'public-market', 'order-quota', 'transfer-quota', 'position-history', 'futures-pnl'] as const
export type Capability = (typeof CAPABILITIES)[number]

export type CapabilityState = 'unknown' | 'available' | 'unavailable'

const NOT_FOUND = 1017
const UNKNOWN_CHANNEL = 1004

const known = new Map<Capability, CapabilityState>()
const listeners = new Set<() => void>()

/**
 * REST：带 1017 信封的 404（代理层的裸 404 不算）。对集合／路由级的调用，它表示该能力在这次部署里没开；
 * 对按编号查对象的调用它只是「找不到」，那里不要用这个函数。
 */
export function isNotEnabled(e: unknown): boolean {
  return e instanceof ApiError && e.status === 404 && e.envelope?.errCode === NOT_FOUND
}

/** WS：订阅了这条连接上不存在的频道。channel 给了就只认那个频道的错误帧。 */
export function isChannelNotEnabled(frame: WsFrame, channel?: string): boolean {
  return frame.kind === 'error' && frame.envelope.errCode === UNKNOWN_CHANNEL && (channel === undefined || frame.channel === channel)
}

export function capabilityState(cap: Capability): CapabilityState {
  return known.get(cap) ?? 'unknown'
}

export function markCapability(cap: Capability, state: 'available' | 'unavailable'): void {
  if (known.get(cap) === state) return
  known.set(cap, state)
  for (const l of listeners) l()
}

/**
 * 包一次需要某项能力的调用：成功记「已开启」，得 404/1017 记「未开启」，别的失败不下结论；错误照常抛出。
 * 调用方接住后用 isNotEnabled(e) 区分「未开启」与真的出错。
 */
export async function withCapability<T>(cap: Capability, call: () => Promise<T>): Promise<T> {
  try {
    const v = await call()
    markCapability(cap, 'available')
    return v
  } catch (e) {
    if (isNotEnabled(e)) markCapability(cap, 'unavailable')
    throw e
  }
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}

/** 某项能力目前知道的状态；unknown = 还没调用过。入口（按钮、导航项）可以据此在「未开启」时隐藏。 */
export function useCapability(cap: Capability): CapabilityState {
  return useSyncExternalStore(subscribe, () => capabilityState(cap), () => 'unknown')
}

/** 测试用。 */
export function resetCapabilitiesForTest(): void {
  known.clear()
  listeners.clear()
}

/** 只有公共行情网关（行情历史库）才有的 K 线周期。 */
export const PUBLIC_ONLY_KLINE_INTERVALS: readonly string[] = ['4h', '1d']

/**
 * K 线请求得 422/1001 且请求的是 4 小时或 1 天周期：这次部署没有这两个周期（不在公共行情网关上）。
 * 行情包据此**只隐藏这两个周期**，其余周期照常；别的周期得 1001 是真的参数错误，照常报错。
 */
export function isKlineIntervalUnavailable(e: unknown, interval: string): boolean {
  return e instanceof ApiError && e.status === 422 && e.envelope?.errCode === 1001 && PUBLIC_ONLY_KLINE_INTERVALS.includes(interval)
}
