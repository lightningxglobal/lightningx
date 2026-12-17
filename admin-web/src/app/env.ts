import { ADMIN_BASE } from '../api/http.ts'
import { parseDurationMs } from '../shared/refresh/parseDuration.ts'

// 观测站地址：默认同源 /dash/（由代理转发），可用 VITE_OBSERVATORY_URL 覆盖。
export const OBSERVATORY_URL: string = (import.meta.env.VITE_OBSERVATORY_URL as string | undefined) ?? '/dash/'
export const ADMIN_BASE_PATH = ADMIN_BASE

// 空闲自动退出（毫秒），默认 15 分钟，可用 VITE_IDLE_TIMEOUT_MS 覆盖。
export function configuredIdleMs(): number | null {
  const raw = import.meta.env.VITE_IDLE_TIMEOUT_MS as string | undefined
  if (!raw) return null
  const n = parseDurationMs(raw)
  return n !== null && n > 0 ? n : null
}

function envMs(raw: string | undefined, dflt: number): number {
  const n = parseDurationMs(raw)
  return n !== null && n > 0 ? n : dflt
}

// 刷新框架配置（毫秒）：默认间隔、最小间隔、退避上限，均可用环境变量覆盖，不写死成业务上限。
// 公共行情刷新配置（毫秒）：ticker 默认 30 秒；合约表变化慢，默认 5 分钟；
// 9001（行情统计未部署）按低频固定间隔重试，不做指数退避，默认 2 分钟。最小间隔沿用 refreshConfig().minMs。
export function marketRefreshConfig(): { tickerMs: number; instrumentsMs: number; notDeployedMs: number } {
  return {
    tickerMs: envMs(import.meta.env.VITE_REFRESH_TICKER_MS as string | undefined, 30_000),
    instrumentsMs: envMs(import.meta.env.VITE_REFRESH_INSTRUMENTS_MS as string | undefined, 300_000),
    notDeployedMs: envMs(import.meta.env.VITE_REFRESH_NOT_DEPLOYED_MS as string | undefined, 120_000),
  }
}

export function refreshConfig(): { defaultMs: number; minMs: number; backoffMaxMs: number } {
  return {
    defaultMs: envMs(import.meta.env.VITE_REFRESH_STATE_MS as string | undefined, 10_000),
    minMs: envMs(import.meta.env.VITE_REFRESH_MIN_MS as string | undefined, 2_000),
    backoffMaxMs: envMs(import.meta.env.VITE_REFRESH_BACKOFF_MAX_MS as string | undefined, 60_000),
  }
}

// 写请求的客户端超时（毫秒），环境变量 VITE_WRITE_TIMEOUT_MS，默认 60000，非法值回退默认。
// 这是客户端「等多久就判定结果未知」的超时：到点只取消等待、把请求按「结果未知」处理并保留未决记录，不自动重发；
// 它不是业务上限，也与读请求的刷新退避无关。
export function writeTimeoutMs(): number {
  return envMs(import.meta.env.VITE_WRITE_TIMEOUT_MS as string | undefined, 60_000)
}
