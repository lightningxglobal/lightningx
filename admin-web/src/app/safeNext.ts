import type { Router } from 'vue-router'

const ORIGIN = 'http://admin.invalid'

// next 只允许站内路径，防开放重定向：必须以单个 / 开头，无反斜杠与控制字符，解析后仍同源；
// 不回到登录页本身；若给了 router，还必须能匹配到真实页面（不是 404）。
export function sanitizeNext(raw: unknown, router?: Router): string | null {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 512) return null
  if (!raw.startsWith('/') || raw.startsWith('//')) return null
  // eslint-disable-next-line no-control-regex
  if (raw.includes('\\') || /[\u0000-\u001f\u007f]/.test(raw)) return null
  let u: URL
  try {
    u = new URL(raw, ORIGIN)
  } catch {
    return null
  }
  if (u.origin !== ORIGIN) return null
  const path = u.pathname + u.search + u.hash
  if (u.pathname === '/login') return null
  // 规范化（如 /../..//x）之后再校验一次：不得变成以 // 开头
  if (path.startsWith('//')) return null
  if (router) {
    const r = router.resolve(path)
    if (r.name === undefined || r.name === 'not-found' || r.name === 'login' || r.name === 'forbidden') return null
  }
  return path
}
