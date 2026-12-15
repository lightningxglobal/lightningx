// 注册时的邮箱（必填）与手机号（可选）：镜像 Go 侧 internal/contactfmt 的规则，两边读同一份
// testdata/contact/normalize.json。手写扫描器、不用带嵌套量词的正则（避免回溯）。
// 服务端才是准绳；这里只是让用户少等一次往返。

const isSpace = (c: number): boolean => c === 0x20 || (c >= 0x09 && c <= 0x0d)

const isLower = (c: number): boolean => c >= 0x61 && c <= 0x7a
const isDigit = (c: number): boolean => c >= 0x30 && c <= 0x39

function validLabel(l: string): boolean {
  if (l.length < 1 || l.length > 63 || l.startsWith('-') || l.endsWith('-')) return false
  for (let i = 0; i < l.length; i++) {
    const c = l.charCodeAt(i)
    if (!isLower(c) && !isDigit(c) && c !== 0x2d) return false
  }
  return true
}

function validDomain(d: string): boolean {
  const labels = d.split('.')
  if (labels.length < 2) return false
  if (!labels.every(validLabel)) return false
  const tld = labels[labels.length - 1] as string
  if (tld.length < 2) return false
  for (let i = 0; i < tld.length; i++) if (!isLower(tld.charCodeAt(i))) return false
  return true
}

function validLocal(l: string): boolean {
  if (l.length < 1 || l.length > 64 || l.startsWith('.') || l.endsWith('.')) return false
  let prevDot = false
  for (let i = 0; i < l.length; i++) {
    const c = l.charCodeAt(i)
    if (c === 0x2e) {
      if (prevDot) return false
      prevDot = true
      continue
    }
    prevDot = false
    // [a-z0-9_%+-]
    if (!isLower(c) && !isDigit(c) && c !== 0x5f && c !== 0x25 && c !== 0x2b && c !== 0x2d) return false
  }
  return true
}

/** 规范化邮箱；非法返回 null。先查长度与 ASCII，再转小写。 */
export function normalizeEmail(input: string): string | null {
  let start = 0
  let end = input.length
  while (start < end && isSpace(input.charCodeAt(start))) start++
  while (end > start && isSpace(input.charCodeAt(end - 1))) end--
  const s = input.slice(start, end)
  if (s.length < 3 || s.length > 254) return null
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i)
    if (c < 0x21 || c > 0x7e) return null
  }
  const lower = s.toLowerCase()
  const at = lower.indexOf('@')
  if (at < 1 || at !== lower.lastIndexOf('@')) return null
  if (!validLocal(lower.slice(0, at)) || !validDomain(lower.slice(at + 1))) return null
  return lower
}

/** 规范化手机号（E.164）；非法返回 null。 */
export function normalizePhone(input: string): string | null {
  if (input.length === 0 || input.length > 64) return null
  let out = ''
  for (let i = 0; i < input.length; i++) {
    const ch = input.charAt(i)
    const c = input.charCodeAt(i)
    if (ch === ' ' || ch === '-' || ch === '(' || ch === ')' || ch === '.') continue
    if (ch === '+' && out === '') out = '+'
    else if (isDigit(c) && out !== '') out += ch
    else return null
  }
  const digits = out.length - 1
  if (out === '' || digits < 8 || digits > 15 || out.charAt(1) === '0') return null
  return out
}

// 错误是 account 命名空间里的文案键，显示时再取词。
export interface ContactErrors {
  email?: 'validate.emailRequired' | 'validate.emailFormat'
  phone?: 'validate.phoneFormat'
}

/** 邮箱必填（A4d，与服务端的「请填写邮箱」一致）；手机号空串表示不提供，仅含空白的串是错误。 */
export function validateContact(email: string, phone: string): ContactErrors {
  const errors: ContactErrors = {}
  if (email === '') errors.email = 'validate.emailRequired'
  else if (normalizeEmail(email) === null) errors.email = 'validate.emailFormat'
  if (phone !== '' && normalizePhone(phone) === null) errors.phone = 'validate.phoneFormat'
  return errors
}

export interface Contact {
  email?: string
  phone?: string
}
