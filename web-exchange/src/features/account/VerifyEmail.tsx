// 邮箱验证：发码、确认两步。/verify-email 页是居中的认证卡片；安全中心的「验证」按钮把同一个流程放进对话框。
// 今天没有读口能告诉页面「邮箱是否已验证」，所以不显示状态，只在确认成功时告知（规划 5.4）。
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useLocation } from 'react-router'
import { RustError } from '../../api/rust/http'
import { confirmEmailVerify, sendEmailVerifyCode } from '../../api/auth'
import { loginPath, nextFromSearch, PATHS } from '../../app/paths'
import { useSession } from '../../app/session/SessionProvider'
import { isNotEnabled, withCapability } from '../../shared/errors/capability'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, ErrorNotice, Notice, Skeleton, UnavailableState } from '../../shared/ui'
import { AuthCard, enterPending, flushEnter, OTP_RE, useToken } from './common'
import { MockHint } from './mock'
import { OpBody } from './OpForm'

/** 发码 + 确认。不带外壳，放进卡片或对话框都行。 */
export function VerifyEmailFlow({ token, onVerified, onClose, nextPath }: { token: string; onVerified?: () => void; onClose?: () => void; nextPath?: string }) {
  const { t } = useTranslation('account')
  const [sent, setSent] = useState(false)
  const [sendError, setSendError] = useState<unknown>(null)
  const [unavailable, setUnavailable] = useState(false)
  const [send, sending] = useAsyncAction(async () => {
    setSent(false)
    setSendError(null)
    try {
      await withCapability('email-verification', () => sendEmailVerifyCode(token))
      setSent(true)
    } catch (e) {
      if (isNotEnabled(e)) setUnavailable(true)
      else setSendError(e)
    }
  })
  if (unavailable) return <><UnavailableState /><MockHint /></>
  return (
    <div className="acct-group">
      <div className="acct-step">
        <p className="muted">{t('verify.sendBody')}</p>
        {sendError instanceof RustError && sendError.status === 503
          ? <Notice kind="warn">{t('verify.mailUnavailable')}</Notice>
          : sendError !== null && <ErrorNotice error={sendError} onRetry={() => void send()} retrying={sending} />}
        {sent && <Notice kind="success">{t('verify.sent')}</Notice>}
        <div className="acct-actions"><Button variant={sent ? 'default' : 'primary'} loading={sending} onClick={() => void send()}>{sent ? t('verify.resend') : t('verify.send')}</Button></div>
      </div>
      <OpBody
        testId="verify-confirm"
        fields={[{ name: 'code', label: t('verify.code'), autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) }]}
        submitLabel={t('verify.confirm')}
        requiredMessage={t('validate.codeRequired')}
        run={(v) => withCapability('email-verification', () => confirmEmailVerify(token, v['code'] ?? ''))}
        successMessage={t('verify.done')}
        onSuccess={() => onVerified?.()}
        {...(onClose === undefined ? { afterSuccess: <Link to={nextPath ?? PATHS.trade}>{nextPath === undefined ? t('verify.toTrade') : t('verify.continue')}</Link> } : { onClose })}
        scenarios={{ 1001: t('verify.badCode'), 6002: t('verify.emailTaken') }}
      />
    </div>
  )
}

export function VerifyEmailPage() {
  const { t } = useTranslation('account')
  const { status } = useSession()
  const token = useToken()
  const { search } = useLocation()
  const hasNext = new URLSearchParams(search).has('next')
  const next = hasNext ? nextFromSearch(search) : undefined
  usePageTitle(t('title.verifyEmail'))
  useEffect(() => { flushEnter() }, []) // 刚注册的人：页面挂上后才建立会话（见 common.tsx）
  let body
  if (status === 'restoring' || status === 'leaving' || (token === null && enterPending())) body = <Skeleton rows={3} /> // 刚注册：会话马上交接过来，第一帧不闪「请先登录」
  else if (token === null) {
    body = (
      <Notice kind="info" title={t('verify.loginFirst')}>
        <Link to={loginPath(PATHS.verifyEmail)}>{t('verify.toLogin')}</Link>
      </Notice>
    )
  } else body = <VerifyEmailFlow token={token} {...(next === undefined ? {} : { nextPath: next })} />
  return (
    <AuthCard title={t('title.verifyEmail')} subtitle={t('verify.description')} below={next !== undefined && token !== null ? <p className="hint login-below"><Link to={next}>{t('verify.skip')}</Link></p> : undefined}>
      {body}
    </AuthCard>
  )
}
