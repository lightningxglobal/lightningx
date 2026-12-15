// 平台暂停状态：GET /api/v1/platform-status（需要 read 范围的凭据）与私有 WS 的 platform 频道。
// 契约：docs/web-api/openapi.yaml 的 PlatformStatus、docs/web-api/websocket-private.md 的 platform channel。
// UNKNOWN 不等于暂停：界面只提示，不要据此禁用下单。
import { V1 } from '../apiPaths'
import { request } from './client'

export const PLATFORM_STATES = ['RUNNING', 'PAUSED', 'UNKNOWN'] as const
export type PlatformState = (typeof PLATFORM_STATES)[number]

export interface PlatformStatus {
  state: PlatformState
}

/** 没有 seq：每一帧都是完整状态，直接替换本地状态。 */
export interface PlatformFrame {
  kind: 'snapshot' | 'update'
  state: PlatformState
}

type Obj = Record<string, unknown>

function obj(v: unknown, path: string): Obj {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new Error(`${path} 应为对象`)
  return v as Obj
}

/**
 * state 必填且必须是字符串（缺失、类型不对都抛错）；契约写明「遇到本表以外的取值按 UNKNOWN 处理」，
 * 所以未知的字符串解成 UNKNOWN——绝不解成 RUNNING。
 */
export function platformStatusFromWire(raw: unknown, path = 'platformStatus'): PlatformStatus {
  const o = obj(raw, path)
  if (!Object.hasOwn(o, 'state')) throw new Error(`${path}.state 缺失`)
  const v = o['state']
  if (typeof v !== 'string') throw new Error(`${path}.state 应为字符串，实际 ${typeof v}`)
  return { state: PLATFORM_STATES.find((s) => s === v) ?? 'UNKNOWN' }
}

/** 不是 platform 频道的数据帧（别的频道、subscribed 回执、error 帧、将来的新帧类型）返回 null。 */
export function platformFrameFromWire(raw: unknown): PlatformFrame | null {
  const o = obj(raw, 'frame')
  if (o['channel'] !== 'platform') return null
  const type = o['type']
  if (type !== 'snapshot' && type !== 'update') return null
  if (!Object.hasOwn(o, 'data')) throw new Error('frame.data 缺失')
  return { kind: type, state: platformStatusFromWire(o['data'], 'frame.data').state }
}

export async function getPlatformStatus(token: string): Promise<PlatformStatus> {
  return platformStatusFromWire(await request('GET', `${V1}/platform-status`, { token }))
}
