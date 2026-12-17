// /reset-password：忘记密码两步，在同一张居中卡片里。申请重置码（不论用户是否存在应答都一样，页面统一说「如果该账户绑定了
// 已验证邮箱…」），再用重置码设新密码（始终给一个可选的验证码框：前端不知道账户有没有开验证器）。
import { rust } from '../../api/rust/http'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { confirmPasswordReset, requestPasswordReset } from '../../api/auth'
import { PATHS } from '../../app/paths'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { AuthCard, OTP_RE, strongPassword, RECOVERY_RE } from './common'
import { OpBody } from './OpForm'

export function ResetPasswordPage() {
  const { t } = useTranslation('account')
  const [step, setStep] = useState<'request' | 'confirm'>('request')
  usePageTitle(t('title.resetPassword'))
  return (
    <AuthCard
      title={t('title.resetPassword')}
      subtitle={step === 'request' ? t('reset.requestTitle') : t('reset.confirmTitle')}
      below={<p className="hint login-below"><Link to={PATHS.login}>{t('reset.toLogin')}</Link></p>}
    >
      {step === 'request' ? (
        <>
          <OpBody
            key="request"
            testId="reset-request"
            fields={[{ name: 'username', label: t(rust ? 'login.email' : 'login.username'), autoComplete: 'username', check: (v) => ((rust ? /^[^@\s]+@[^@\s]+\.[^@\s]+$/ : /^[A-Za-z0-9_]{3,32}$/).test(v.trim()) ? undefined : t('validate.usernameFormat')) }]}
            submitLabel={t('reset.request')}
            requiredMessage={t('validate.usernameRequired')}
            run={(v) => requestPasswordReset((v['username'] ?? '').trim())}
            successMessage={t('reset.requested')}
            onSuccess={() => setStep('confirm')}
          />
          <p className="hint"><button type="button" className="link" onClick={() => setStep('confirm')}>{t('reset.haveCode')}</button></p>
        </>
      ) : (
        <OpBody
          key="confirm"
          testId="reset-confirm"
          intro={<p className="muted">{t('reset.requested')}</p>}
          fields={[
            { name: 'token', label: t('reset.token'), check: (v) => (/^[0-9a-f]{32}$/.test(v.trim()) ? undefined : t('reset.tokenFormat')) },
            { name: 'next', hint: t('validate.passwordPolicy'), label: t('reset.newPassword'), secret: true, autoComplete: 'new-password', check: (v) => (!strongPassword(v) ? t('validate.passwordPolicy') : undefined) },
            { name: 'again', label: t('reset.newPasswordAgain'), secret: true, autoComplete: 'new-password', check: (v, all) => (v === all['next'] ? undefined : t('validate.mismatch')) },
            { name: 'code', label: t('reset.code'), optional: true, hint: t('reset.codeHint'), autoComplete: 'one-time-code', check: (v) => (OTP_RE.test(v) || RECOVERY_RE.test(v) ? undefined : t('validate.codeFormat')) },
          ]}
          submitLabel={t('reset.confirm')}
          requiredMessage={t('validate.required')}
          run={(v) => confirmPasswordReset((v['token'] ?? '').trim(), v['next'] ?? '', v['code'])}
          successMessage={t('reset.done')}
          afterSuccess={<Link to={PATHS.login}>{t('reset.toLogin')}</Link>}
          scenarios={{ 2010: t('reset.invalid') }}
        />
      )}
    </AuthCard>
  )
}
