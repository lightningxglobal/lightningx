import {rust} from './rust/http'
import {read} from './rust/http'
// 账户安全（账户包的领域文件）：改密、退出所有设备、冻结、验证器、恢复码、更换邮箱。
// 这些路径都只认会话令牌；改密、退出所有设备、冻结、更换邮箱成功后当前令牌失效（调用方清会话）。
import { V1 } from '../apiPaths'
import { request } from './accountRequest'

function strArray(v: unknown, key: string): string[] {
  const a = typeof v === 'object' && v !== null ? (v as Record<string, unknown>)[key] : undefined
  if (!Array.isArray(a) || !(a as unknown[]).every((x) => typeof x === 'string')) throw new Error(`响应缺少字符串数组字段 ${key}`)
  return a as string[]
}

function strOf(v: unknown, key: string): string {
  const s = typeof v === 'object' && v !== null ? (v as Record<string, unknown>)[key] : undefined
  if (typeof s !== 'string') throw new Error(`响应缺少字符串字段 ${key}`)
  return s
}

/** totp：账户开了验证器时要带（验证码）；没开就省略。 */
function withTotp(body: Record<string, string>, totp: string | undefined): Record<string, string> {
  return totp === undefined || totp === '' ? body : { ...body, totp }
}

export async function changePassword(token: string, p: { currentPassword: string; newPassword: string; totp?: string }): Promise<void> {
  if(rust) return read<void>('user/password',token,{current_password:p.currentPassword,new_password:p.newPassword,totp:p.totp},undefined,'PATCH')
  await request('POST', `${V1}/auth/password/change`, { token, body: withTotp({ current_password: p.currentPassword, new_password: p.newPassword }, p.totp) })
}

/** 一种安全提醒邮件的设置（功能清单 10.7.7）：canDisable 为假的种类恒为开启。 */
export interface NotificationPref { kind: string; enabled: boolean; canDisable: boolean }

function notificationPrefsFromWire(v: unknown): NotificationPref[] {
  const prefs = typeof v === 'object' && v !== null ? (v as Record<string, unknown>)['prefs'] : undefined
  if (!Array.isArray(prefs)) throw new Error('prefs 缺失')
  return prefs.map((p: unknown, i) => {
    const o = typeof p === 'object' && p !== null ? (p as Record<string, unknown>) : {}
    if (typeof o['kind'] !== 'string' || typeof o['enabled'] !== 'boolean' || typeof o['can_disable'] !== 'boolean') throw new Error(`prefs[${i}] 形状不对`)
    return { kind: o['kind'], enabled: o['enabled'], canDisable: o['can_disable'] }
  })
}

/** 读取通知偏好（只认会话令牌）。 */
export async function getNotificationPrefs(token: string): Promise<NotificationPref[]> {
  if (rust) return notificationPrefsFromWire(await read('auth/notifications', token))
  return notificationPrefsFromWire(await request('GET', `${V1}/auth/notifications`, { token }))
}

/** 开关可关闭的提醒（只认会话令牌、不要密码）；关掉任何一种，服务端都会恒发一封「通知设置已更改」。 */
export async function setNotificationPrefs(token: string, prefs: Record<string, boolean>): Promise<NotificationPref[]> {
  if (rust) return notificationPrefsFromWire(await read('auth/notifications', token, { prefs }, undefined, 'PUT'))
  return notificationPrefsFromWire(await request('PUT', `${V1}/auth/notifications`, { token, body: { prefs } }))
}

export async function logoutAll(token: string, p: { password: string; totp?: string }): Promise<void> {
  if (rust) return read<void>('auth/logout-all', token, withTotp({ password: p.password }, p.totp))
  await request('POST', `${V1}/auth/logout-all`, { token, body: withTotp({ password: p.password }, p.totp) })
}

export async function freezeAccount(token: string, p: { password: string; totp?: string }): Promise<void> {
  if (rust) return read<void>('auth/freeze', token, withTotp({ password: p.password }, p.totp))
  await request('POST', `${V1}/auth/freeze`, { token, body: withTotp({ password: p.password }, p.totp) })
}

/** 绑定验证器第一步：种子与 otpauth 地址只返回这一次，调用方只放在组件状态里、不存储不打印。 */
export type GoogleProof = { credential: string; browser: string }

export async function totpEnroll(token: string, password: string | GoogleProof): Promise<{ seed: string; uri: string }> {
  const r = rust ? await read('auth/totp/enroll', token, typeof password === 'string' ? { password } : { google: password }) : await request('POST', `${V1}/auth/totp/enroll`, { token, body: { password } })
  return { seed: strOf(r, 'seed'), uri: strOf(r, 'uri') }
}

/** 恢复码应答：服务端已经成功，但应答形状不对就返回 null（不抛错：抛了调用方就以为失败，而验证器其实已经启用）。 */
function codesOrNull(r: unknown): string[] | null {
  try {
    return strArray(r, 'recovery_codes')
  } catch {
    return null
  }
}

/**
 * 确认绑定：密码、发到邮箱的验证码、验证器当前的验证码三样；返回 10 个恢复码（只此一次）。
 * 返回 null = 已启用，但应答里的恢复码读不出来：界面提示用户立即重新生成。
 */
export async function totpConfirm(token: string, p: { password: string; emailCode: string; code: string }): Promise<string[] | null> {
  const r = rust ? await read('auth/totp/confirm', token, { password: p.password || undefined, email_code: p.emailCode || undefined, code: p.code }) : await request('POST', `${V1}/auth/totp/confirm`, { token, body: { password: p.password, email_code: p.emailCode, code: p.code } })
  return codesOrNull(r)
}

/** 停用：密码与验证码；丢了设备时 code 填恢复码并加 emailCode。 */
export async function totpDisable(token: string, p: { password: string; google?: GoogleProof | undefined; code: string; emailCode?: string }): Promise<void> {
  const body: Record<string, string> = { password: p.password, code: p.code }
  if (p.emailCode !== undefined && p.emailCode !== '') body['email_code'] = p.emailCode
  if (rust) return read<void>('auth/totp/disable', token, p.google ? { google: p.google, code: p.code, email_code: p.emailCode } : body)
  await request('POST', `${V1}/auth/totp/disable`, { token, body })
}

export async function recoveryCodesRemaining(token: string): Promise<number> {
  const r = rust ? await read('auth/recovery-codes', token) : await request('GET', `${V1}/auth/recovery-codes`, { token })
  const n = typeof r === 'object' && r !== null ? (r as Record<string, unknown>)['remaining'] : undefined
  if (typeof n !== 'number' || !Number.isInteger(n) || n < 0) throw new Error('响应缺少整数字段 remaining')
  return n
}

/** 重新生成：旧码全部作废；返回的新码只此一次。 */
export async function regenerateRecoveryCodes(token: string, p: { password: string; google?: GoogleProof | undefined; code: string }): Promise<string[] | null> {
  const r = rust ? await read('auth/recovery-codes/regenerate', token, p.google ? { google: p.google, code: p.code } : p) : await request('POST', `${V1}/auth/recovery-codes/regenerate`, { token, body: { password: p.password, code: p.code } })
  return codesOrNull(r) // null：旧码已作废、新码读不出来，界面提示再重新生成一次
}

/** 更换邮箱前，当前邮箱已验证时先发一次性码到当前邮箱。 */
export async function sendEmailChangeCode(token: string): Promise<void> {
  if (rust) return read<void>('auth/email/otp/send', token, { action: 'email_change' })
  await request('POST', `${V1}/auth/email/otp/send`, { token, body: { action: 'email_change' } })
}

export async function changeEmail(token: string, p: { newEmail: string; password: string; totp?: string; emailCode?: string }): Promise<void> {
  const body: Record<string, string> = { new_email: p.newEmail, password: p.password }
  if (p.totp !== undefined && p.totp !== '') body['totp'] = p.totp
  if (p.emailCode !== undefined && p.emailCode !== '') body['email_code'] = p.emailCode
  if (rust) return read<void>('auth/email/change', token, body)
  await request('POST', `${V1}/auth/email/change`, { token, body })
}
