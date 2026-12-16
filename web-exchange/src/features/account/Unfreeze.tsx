import { rust } from '../../api/rust/http'
// /unfreeze：自助解冻两步，在同一张居中卡片里（功能清单 10.7.5）。不用登录。只有自己冻结（安全中心的「冻结账户」）的账户能解冻；
// 被合规或运营冻结的只能由运营解冻。服务端为防探测，申请一律 200、确认的各种失败一律同一个 401/2010，所以页面也不说明原因。
// 成功不会自动登录：冻结时结束的会话与撤销的 API Key 不恢复。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { confirmUnfreeze, requestUnfreeze } from '../../api/auth'
import { PATHS } from '../../app/paths'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { AuthCard, OTP_RE, RECOVERY_RE } from './common'
import { OpBody } from './OpForm'

export function UnfreezePage() {
  const { t } = useTranslation('account')
  const [step, setStep] = useState<'request' | 'confirm'>('request')
  const [name, setName] = useState('')
  usePageTitle(t('title.unfreeze'))
  const usernameCheck = (v: string) => ((rust ? /^[^@\s]+@[^@\s]+\.[^@\s]+$/ : /^[A-Za-z0-9_]{3,32}$/).test(v.trim()) ? undefined : t('validate.usernameFormat'))
  return (
    <AuthCard
      title={t('title.unfreeze')}
      subtitle={step === 'request' ? t('unfreeze.requestTitle') : t('unfreeze.confirmTitle')}
      below={<p className="hint login-below"><Link to={PATHS.login}>{t('unfreeze.toLogin')}</Link></p>}
    >
      <p className="muted">{t('unfreeze.description')}</p>
      {step === 'request' ? (
        <>
          <OpBody
            key="request"
            testId="unfreeze-request"
            fields={[{ name: 'username', label: t(rust ? 'login.email' : 'login.username'), autoComplete: 'username', check: usernameCheck }]}
            submitLabel={t('unfreeze.request')}
            requiredMessage={t('validate.usernameRequired')}
            run={async (v) => { setName((v['username'] ?? '').trim()); await requestUnfreeze((v['username'] ?? '').trim()) }}
            successMessage={t('unfreeze.requested')}
            onSuccess={() => setStep('confirm')}
          />
          <p className="hint"><button type="button" className="link" onClick={() => setStep('confirm')}>{t('unfreeze.haveCode')}</button></p>
        </>
      ) : (
        <OpBody
          key="confirm"
          testId="unfreeze-confirm"
          intro={<p className="muted">{t('unfreeze.requested')}</p>}
          fields={[
            { name: 'username', label: t(rust ? 'login.email' : 'login.username'), autoComplete: 'username', check: usernameCheck },
            { name: 'password', label: t('unfreeze.password'), secret: true, autoComplete: 'current-password' },
            { name: 'emailCode', label: t('unfreeze.emailCode'), autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) },
            { name: 'code', label: t('unfreeze.authCode'), optional: true, hint: t('unfreeze.authCodeHint'), autoComplete: 'one-time-code', check: (v) => (OTP_RE.test(v) || RECOVERY_RE.test(v) ? undefined : t('validate.codeFormat')) },
          ]}
          prefill={{ username: name }}
          submitLabel={t('unfreeze.confirm')}
          requiredMessage={t('validate.required')}
          run={(v) => confirmUnfreeze({ username: (v['username'] ?? '').trim(), password: v['password'] ?? '', emailCode: v['emailCode'] ?? '', ...(v['code'] ? { code: v['code'] } : {}) })}
          successMessage={t('unfreeze.done')}
          afterSuccess={<Link to={PATHS.login}>{t('unfreeze.toLogin')}</Link>}
          scenarios={{ 2010: t('unfreeze.invalid') }}
        />
      )}
    </AuthCard>
  )
}
