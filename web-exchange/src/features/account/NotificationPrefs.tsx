// 安全中心的「登入提醒」：可關閉的安全提醒郵件（今天只有新地址登入、新裝置登入兩種）的開關（功能清單 10.7.7）。
// 與本頁其他設定一樣，頁面本身沒有輸入框：每一項是一行，狀態標籤加一個「開啟／關閉」按鈕。
// 其餘安全提醒恆為開啟、不列出；關掉任何一種，服務端都會恆發一封「通知設定已更改」。後端沒有這個能力（404/1017）時整塊不顯示。
import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getNotificationPrefs, setNotificationPrefs, type NotificationPref } from '../../api/security'
import { isNotEnabled } from '../../shared/errors/capability'
import { Button, ErrorNotice, Tag, useToast } from '../../shared/ui'
import { RowIcon } from './icons'

export function NotificationPrefsCard({ token }: { token: string }) {
  const { t } = useTranslation('account')
  const toast = useToast()
  const [prefs, setPrefs] = useState<NotificationPref[] | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [absent, setAbsent] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)
  const [nonce, setNonce] = useState(0)

  useEffect(() => {
    let alive = true
    setError(null)
    getNotificationPrefs(token).then(
      (p) => { if (alive) setPrefs(p) },
      (e: unknown) => { if (!alive) return; if (isNotEnabled(e)) setAbsent(true); else setError(e) },
    )
    return () => { alive = false }
  }, [token, nonce])

  const toggle = useCallback(async (kind: string, enabled: boolean) => {
    setBusy(kind)
    setError(null)
    try {
      setPrefs(await setNotificationPrefs(token, { [kind]: enabled }))
      toast({ kind: 'success', title: enabled ? t('notify.on') : t('notify.off') })
    } catch (e) {
      setError(e)
    } finally {
      setBusy(null)
    }
  }, [token, toast, t])

  if (absent) return null
  const optional = (prefs ?? []).filter((p) => p.canDisable)
  return (
    <section className="acct-card" aria-labelledby="acct-notify-title" data-testid="notification-prefs">
      <h2 id="acct-notify-title" className="acct-card-title">{t('notify.title')}</h2>
      <p className="muted acct-card-note">{t('notify.description')}</p>
      {error !== null && <ErrorNotice error={error} onRetry={() => setNonce((n) => n + 1)} />}
      <ul>
        {optional.map((p) => (
          <li key={p.kind} className="acct-row" data-testid={`notify-${p.kind}`}>
            <span className="acct-row-badge"><RowIcon name="mail" /></span>
            <div className="acct-row-text">
              <strong>{t(`notify.kinds.${p.kind}`, { defaultValue: p.kind })}</strong>
            </div>
            <Tag tone={p.enabled ? 'ok' : 'neutral'}>{p.enabled ? t('notify.stateOn') : t('notify.stateOff')}</Tag>
            <div className="acct-row-actions">
              <Button loading={busy === p.kind} disabled={busy !== null} onClick={() => void toggle(p.kind, !p.enabled)}>
                {p.enabled ? t('notify.turnOff') : t('notify.turnOn')}
              </Button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  )
}
