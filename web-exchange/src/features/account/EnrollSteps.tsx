// 绑定验证器的引导式三步里的第 2 步与步骤外壳：扫描二维码，或展开「无法扫描？手动输入密钥」。
// 二维码与手动密钥来自同一个服务端应答（seed 与 uri），前端只展示、不改写。显示期间对话框上锁（useDialogLock）；
// 种子只在这个组件的状态里，不写存储、不打印。算法参数（位数、周期）只在应答的 uri 里有才显示，没有就只写通用说明。
import { useId, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Button, Notice } from '../../shared/ui'
import { useDialogLock } from './common'
import { QrCode } from './QrCode'

/** 密钥按 4 位一组加空格显示，便于对着手机输入。 */
export function groupKey(seed: string): string {
  return seed.replace(/\s+/g, '').match(/.{1,4}/g)?.join(' ') ?? ''
}

/** uri 里带了的算法参数（位数、周期）；没带、或不在合理范围（位数 6–8、周期 15–120 秒）的一律当没给，不往界面上写。 */
export function otpParams(uri: string): { digits?: string; period?: string } {
  try {
    const q = new URL(uri).searchParams
    const digits = q.get('digits')
    const period = q.get('period')
    const okDigits = digits !== null && /^[678]$/.test(digits)
    const okPeriod = period !== null && /^\d{2,3}$/.test(period) && BigInt(period) >= 15n && BigInt(period) <= 120n
    return { ...(okDigits ? { digits } : {}), ...(okPeriod ? { period } : {}) }
  } catch {
    return {}
  }
}

const normSecret = (s: string): string => s.replace(/\s+/g, '').toUpperCase()

/** 二维码里的 secret 与手动密钥必须是同一个：忽略大小写与空格后比对；uri 读不出 secret 也算不一致。 */
export function secretMatches(seed: string, uri: string): boolean {
  try {
    const secret = new URL(uri).searchParams.get('secret')
    return secret !== null && normSecret(secret) === normSecret(seed) && normSecret(seed) !== ''
  } catch {
    return false
  }
}

export function Step({ n, title, children }: { n: number; title: string; children: ReactNode }) {
  return (
    <li className="acct-step-item">
      <span className="acct-step-no" aria-hidden="true">{n}</span>
      <div className="acct-step-body">
        <h3>{title}</h3>
        {children}
      </div>
    </li>
  )
}

export function SeedPanel({ seed, uri }: { seed: string; uri: string }) {
  const { t } = useTranslation('account')
  const [open, setOpen] = useState(false)
  const [copied, setCopied] = useState(false)
  const id = useId()
  useDialogLock(true) // 种子在屏期间不能 Esc／点遮罩／X 关掉
  const params = otpParams(uri)
  if (!secretMatches(seed, uri)) {
    // 应答自相矛盾：二维码与手动密钥会指向两个不同的密钥，哪一个都不能给用户
    return (
      <section className="acct-seed" aria-label={t('totp.seedTitle')} data-testid="seed-panel">
        <Notice kind="danger">{t('totp.seedMismatch')}</Notice>
      </section>
    )
  }
  return (
    <section className="acct-seed" aria-label={t('totp.seedTitle')} data-testid="seed-panel">
      <Notice kind="warn">{t('totp.seedWarning')}</Notice>
      <QrCode text={uri} label={t('totp.qrLabel')} />
      <Button size="sm" variant="ghost" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>{t('totp.manualToggle')}</Button>
      {/* 一直渲染、收起时隐藏：aria-controls 指向的 id 始终存在 */}
      <dl id={id} className="acct-manual" hidden={!open}>
          <dt>{t('totp.manualKey')}</dt>
          <dd>
            <span className="acct-secret-text num" data-testid="manual-key">{groupKey(seed)}</span>
            <Button size="sm" onClick={() => { void navigator.clipboard?.writeText(seed.replace(/\s+/g, '')).then(() => setCopied(true), () => undefined) }}>{copied ? t('secret.copied') : t('secret.copy')}</Button>
          </dd>
          <dt>{t('totp.manualType')}</dt>
          <dd>{t('totp.manualTypeValue')}</dd>
          {params.digits !== undefined && <><dt>{t('totp.manualDigits')}</dt><dd className="num">{params.digits}</dd></>}
          {params.period !== undefined && <><dt>{t('totp.manualPeriod')}</dt><dd className="num">{t('totp.manualSeconds', { count: params.period })}</dd></>}
      </dl>
    </section>
  )
}
