// 危险操作表单校验（docs/specs/admin-web.md §7.5）。纯函数；错误码是 i18n 键的后缀（danger.errors.<field>.<code>）。
// ref：1–64「字节」（UTF-8），无控制字符；reason：1–128「字符」（按码点数），无控制字符。

export type FieldCode = 'required' | 'too_long' | 'control' | 'invalid' | 'specific'

export const REF_MAX_BYTES = 64
export const REASON_MAX_CHARS = 128

export function hasControl(s: string): boolean {
  for (const ch of s) {
    const cp = ch.codePointAt(0) ?? 0
    if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) return true
  }
  return false
}

export function byteLength(s: string): number {
  return new TextEncoder().encode(s).length
}

export function charLength(s: string): number {
  return Array.from(s).length
}

export function validateRef(s: string): FieldCode | null {
  if (s === '') return 'required'
  if (hasControl(s)) return 'control'
  if (byteLength(s) > REF_MAX_BYTES) return 'too_long'
  return null
}

export function validateReason(s: string): FieldCode | null {
  if (s === '') return 'required'
  if (hasControl(s)) return 'control'
  if (charLength(s) > REASON_MAX_CHARS) return 'too_long'
  return null
}

// 目标组：具体组号（十进制数字）或 all。
export function validateGroup(s: string): FieldCode | null {
  if (s === '') return 'required'
  return s === 'all' || /^\d{1,6}$/.test(s) ? null : 'invalid'
}

export function validateInstrument(s: string): FieldCode | null {
  if (s === '') return 'required'
  if (hasControl(s) || /\s/.test(s)) return 'invalid'
  if (charLength(s) > REF_MAX_BYTES) return 'too_long'
  // 目录里的合约名：大写字母开头，只含大写字母、数字、下划线、连字符（internal/contract/instrument 的 symbolCode）；合约号（10）不是符号。
  return /^[A-Z][A-Z0-9_-]*$/.test(s) ? null : 'invalid'
}

// 用户号／账户号：十进制正整数（后端要求），按字符串处理，不经 Number。
export function validateNumericId(s: string): FieldCode | null {
  if (s === '') return 'required'
  return /^[1-9]\d{0,18}$/.test(s) ? null : 'invalid'
}

// 账户限制标志与处置档位的 group 必须指名一个组（一个账户只在一个组里），不能是 all。
export function validateSpecificGroup(s: string): FieldCode | null {
  const g = validateGroup(s)
  if (g) return g
  return s === 'all' ? 'specific' : null
}
