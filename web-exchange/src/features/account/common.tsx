// 账户包内共用的小件：令牌、场景化错误文案、只显示一次的秘密（种子、恢复码、私钥）。
import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { codeOf, CODE } from '../../shared/errors/errors'
import { BRAND } from '../../shared/brand'
import { BrandMark, Button, Dialog, Notice, type DialogProps } from '../../shared/ui'

/** 当前登录令牌句柄；账户页都在登录守卫之内，没有就是还没就绪，调用方不发请求。 */
export function useToken(): string | null {
  return useCurrentAccount()?.token ?? null
}

/** 认证类操作的场景化文案：2010 在这里是「密码或验证码错」，不是登录页那句。其余码用基座按码给的文案。 */
export function useScenario(): (e: unknown) => string | undefined {
  const { t } = useTranslation('account')
  return (e) => (codeOf(e) === CODE.badLogin ? t('error.wrongCredential') : undefined)
}

export const OTP_RE = /^\d{6}$/
export const RECOVERY_RE = /^[A-Za-z0-9]{5}-?[A-Za-z0-9]{5}$/

const commonStems = new Set('password passwd passcode changeme qwerty qwertyuiop qweasd asdfgh zxcvbn qazwsx qwe abc abc123xyz admin administrator letmein welcome iloveyou monkey dragon master sunshine football baseball superman princess trustno default secret login test guest root bitcoin ethereum binance lightningx lightning exchange'.split(' '))

/** New passwords count Unicode characters for the minimum and UTF-8 bytes for the maximum. */
export function strongPassword(p: string): boolean {
  const stem = p.replace(/^[ -@[-`{-~]+|[ -@[-`{-~]+$/g, '').toLowerCase()
    .replaceAll('@', 'a').replaceAll('0', 'o').replaceAll('$', 's')
  return [...p].length >= 8 && passwordBytes(p) <= 128 && /[A-Z]/.test(p) && /[a-z]/.test(p)
    && /[0-9]/.test(p) && /[!-/:-@[-`{-~]/.test(p) && !commonStems.has(stem)
}

export function passwordBytes(p: string): number {
  return new TextEncoder().encode(p).length
}

/** 浏览器下载一段文本（不经任何存储）。 */
export function downloadText(filename: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }))
  const a = document.createElement('a')
  a.href = url
  a.download = filename
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 1000) // 立刻撤会让部分浏览器的下载失败
}

/**
 * 只显示一次的秘密：种子、恢复码、私钥。内容只活在这个组件的 props 里，点「我已保存」就卸载；
 * 不写存储、不打印。
 */
export function OnceSecret({ title, warning, lines, filename, doneLabel, onDone, children }: {
  title: string
  warning: string
  lines: readonly string[]
  filename?: string
  doneLabel?: string
  onDone: () => void
  children?: ReactNode
}) {
  const { t } = useTranslation('account')
  const [copied, setCopied] = useState(false)
  useDialogLock(true) // 秘密显示期间对话框不能被 Esc／点遮罩／X 关掉，只能点「我已保存」
  const text = lines.join('\n')
  return (
    <section className="acct-secret" aria-label={title} data-testid="once-secret">
      <Notice kind="warn" title={title}>{warning}</Notice>
      <pre className="acct-secret-text num" tabIndex={0}>{text}</pre>
      {children}
      <div className="acct-actions">
        <Button size="sm" onClick={() => { void navigator.clipboard?.writeText(text).then(() => setCopied(true), () => undefined) }}>{copied ? t('secret.copied') : t('secret.copy')}</Button>
        {filename !== undefined && <Button size="sm" onClick={() => downloadText(filename, `${text}\n`)}>{t('secret.download')}</Button>}
        <Button size="sm" variant="primary" onClick={onDone}>{doneLabel ?? t('secret.done')}</Button>
      </div>
    </section>
  )
}

/** 认证页（登录、验证邮箱、找回密码）共用的居中卡片：品牌、一句副标题、不超过一屏。 */
export function AuthCard({ subtitle, title, children, below }: { subtitle?: string; title?: string; children: ReactNode; below?: ReactNode }) {
  return (
    <div className="login-page">
      <div className="login-stack">
        <div className="login-card" data-testid="auth-card">
          <div className="brand">
            <BrandMark />
            {BRAND.name}
          </div>
          {title !== undefined && <h1 className="auth-title">{title}</h1>}
          {subtitle !== undefined && <p className="muted">{subtitle}</p>}
          {children}
        </div>
        {below}
      </div>
    </div>
  )
}

// ---- 对话框上锁：显示一次性秘密或请求进行中时，不让 Esc／点遮罩／X 把对话框关掉 ----
interface LockApi { lock: () => () => void; locked: boolean }
const LockContext = createContext<LockApi | null>(null)

/** 在对话框里的组件调用：active 为真期间对话框上锁；没有 LockDialog 包着时什么也不做。 */
export function useDialogLock(active: boolean): void {
  const api = useContext(LockContext)
  const lock = api?.lock
  useEffect(() => (active && lock !== undefined ? lock() : undefined), [active, lock])
}

/** 对话框现在是不是上了锁（有人在显示秘密或请求进行中）：「返回」之类会绕过 Esc／X 拦截的按钮据此隐藏。 */
export function useDialogLocked(): boolean {
  return useContext(LockContext)?.locked ?? false
}

/** 基座 Dialog 的外壳：内容里有人上锁时，关闭请求（Esc、遮罩、X）被忽略；程序自己关（调用方的 onOpenChange）不受影响。 */
export function LockDialog({ onOpenChange, ...props }: DialogProps) {
  const [locks, setLocks] = useState(0)
  const lock = useCallback(() => {
    setLocks((n) => n + 1)
    return () => setLocks((n) => n - 1)
  }, [])
  return (
    <LockContext.Provider value={{ lock, locked: locks > 0 }}>
      <Dialog {...props} locked={locks > 0} onOpenChange={(v) => { if (v || locks === 0) onOpenChange(v) }} />
    </LockContext.Provider>
  )
}

// ---- 注册后的会话交接 ----
// 注册成功后要先把页面导到验证邮箱页，再建立会话；顺序反过来，登录注册页的守卫会抢先把人送回原地址。
// 验证页挂上就调 flushEnter 建立会话；它没挂上（极端情况）则 1.5 秒后兜底建立，不会让刚注册的人停在未登录。
let pendingEnter: (() => void) | null = null

export function flushEnter(): void {
  const f = pendingEnter
  pendingEnter = null
  f?.()
}

export function deferEnter(fn: () => void): void {
  pendingEnter = fn
  setTimeout(flushEnter, 1500)
}

/** 刚注册的人正在把会话交接给验证页（验证页第一帧据此显示骨架屏，不闪「请先登录」）。 */
export function enterPending(): boolean {
  return pendingEnter !== null
}
