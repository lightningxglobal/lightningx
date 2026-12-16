import { read, rust } from '../../api/rust/http'
// 安全中心里验证器与恢复码的三个对话框：绑定（密码 → 种子 → 三样确认 → 恢复码）、停用、恢复码（看剩余、重新生成）。
// 种子与恢复码只在对话框内容的状态里显示一次，点「已保存」或关闭对话框即丢；不写存储、不打印。
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { sendEmailVerifyCode } from '../../api/auth'
import { GoogleButton } from './GoogleButton'
import type { GoogleProof } from '../../api/security'
import { recoveryCodesRemaining, regenerateRecoveryCodes, totpConfirm, totpDisable, totpEnroll } from '../../api/security'
import { isNotEnabled } from '../../shared/errors/capability'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { Button, ErrorNotice, Notice, UnavailableState } from '../../shared/ui'
import { LockDialog, OnceSecret, OTP_RE, RECOVERY_RE, useDialogLocked } from './common'
import { MockHint } from './mock'
import { SeedPanel, Step } from './EnrollSteps'
import { OpBody, type FieldSpec } from './OpForm'

/** 页面据此更新「安全等级」：只记这次页面里亲眼见到的结果，没有读口就不猜。 */
export interface Known {
  totp?: boolean
  recovery?: number
}

interface DialogProps {
  googleOnly?: boolean
  open: boolean
  onOpenChange: (open: boolean) => void
  token: string
  onKnown: (k: Known) => void
}

function useFields() {
  const { t } = useTranslation('account')
  const password: FieldSpec = { name: 'password', label: t('field.password'), secret: true, autoComplete: 'current-password' }
  const otp = (name: string, label: string): FieldSpec => ({ name, label, autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.otpFormat')) })
  return { password, otp, required: t('validate.required') }
}

/** 「发送邮箱验证码」按钮：绑定要邮箱码；用恢复码停用时也要。 */
function MailCode({ token, action }: { token: string; action: string }) {
  const { t } = useTranslation('account')
  const [sent, setSent] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [send, sending] = useAsyncAction(async () => {
    setError(null)
    try {
      if (rust) await read('auth/email/otp/send', token, { action })
      else await sendEmailVerifyCode(token)
      setSent(true)
    } catch (e) {
      setError(e)
    }
  })
  return (
    <div className="acct-actions">
      <Button size="sm" loading={sending} onClick={() => void send()}>{sent ? t('totp.resendMail') : t('totp.sendMail')}</Button>
      {sent && <span className="muted">{t('totp.mailSent')}</span>}
      {error !== null && <ErrorNotice error={error} />}
    </div>
  )
}

function EnrollBody({ googleOnly, token, onKnown, close, onStarted }: { googleOnly: boolean; token: string; onKnown: (k: Known) => void; close: () => void; onStarted: () => void }) {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const { password, otp, required } = useFields()
  const [stage, setStage] = useState<'password' | 'confirm' | 'codes'>('password')
  const [enrollment, setEnrollment] = useState<{ seed: string; uri: string } | null>(null)
  const [codes, setCodes] = useState<string[] | null>([])
  const [giveUp, setGiveUp] = useState(false)
  const [cancelError, setCancelError] = useState<unknown>(null)
  const [discard, discarding] = useAsyncAction(async () => {
    try {
      if (rust) await read('auth/totp/pending', token, {}, undefined, 'DELETE')
      setEnrollment(null)
      close()
    } catch (err) { setCancelError(err) }
  })
  const cancelRef = useRef<HTMLButtonElement>(null)
  useEffect(() => { if (giveUp) cancelRef.current?.focus() }, [giveUp])
  if (stage === 'password') {
    if (googleOnly) return <GoogleButton token={token} reauth={{
      action: 'enroll',
      onProof: async (proof) => {
        setEnrollment(await totpEnroll(token, proof))
        setStage('confirm')
        onStarted()
      },
    }} />
    return (
      <OpBody
        testId="totp-enroll"
        intro={<p className="muted">{t('totp.description')}</p>}
        fields={[password]}
        submitLabel={t('totp.enroll')}
        requiredMessage={required}
        run={async (v) => { setEnrollment(await totpEnroll(token, v['password'] ?? '')); setStage('confirm'); onStarted() }}
        scenarios={{ 1001: t('totp.needVerifiedEmail') }}
      />
    )
  }
  if (stage === 'confirm' && enrollment !== null) {
    // 引导式三步：① 装并打开验证器 App ② 扫码或手动输入密钥 ③ 输入 App 里的验证码确认
    if (giveUp) {
      // 放弃绑定：先二次确认。种子随确认一起销毁；重新绑定会让服务端丢弃上一次未确认的种子，放弃是安全的
      return (
        <div className="acct-confirm" data-testid="enroll-giveup">
          <h3>{t('totp.giveUp.title')}</h3>
          <p>{t('totp.giveUp.body')}</p>
          <div className="acct-actions acct-actions-end">
            <Button ref={cancelRef} onClick={() => setGiveUp(false)}>{tc('action.cancel')}</Button>
            {cancelError !== null && <ErrorNotice error={cancelError} />}
            <Button variant="danger" loading={discarding} onClick={() => void discard()}>{t('totp.giveUp.confirm')}</Button>
          </div>
        </div>
      )
    }
    return (
      <ol className="acct-steps" role="list" data-testid="enroll-steps">
        <Step n={1} title={t('totp.step1.title')}>
          <p className="muted">{t('totp.step1.body')}</p>
          <ul className="acct-apps">{(['google', 'authy', 'microsoft'] as const).map((k) => <li key={k}>{t(`totp.apps.${k}`)}</li>)}</ul>
        </Step>
        <Step n={2} title={t('totp.step2.title')}>
          <SeedPanel seed={enrollment.seed} uri={enrollment.uri} />
        </Step>
        <Step n={3} title={t('totp.step3.title')}>
          <OpBody
            testId="totp-confirm"
            intro={!googleOnly && <p className="muted">{t('totp.step3.body')}</p>}
            fields={googleOnly ? [otp('code', t('totp.appCode'))] : [password, { name: 'emailCode', label: t('field.emailCode'), autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) }, otp('code', t('totp.appCode'))]}
            submitLabel={t('totp.confirm')}
            requiredMessage={required}
            extra={!googleOnly && <MailCode token={token} action="totp_confirm" />}
            run={async (v) => {
              const list = await totpConfirm(token, { password: v['password'] ?? '', emailCode: v['emailCode'] ?? '', code: v['code'] ?? '' })
              setCodes(list)
              setEnrollment(null)
              setStage('codes')
              onKnown(list === null ? { totp: true } : { totp: true, recovery: list.length })
            }}
          />
          <div className="acct-actions"><Button size="sm" variant="ghost" onClick={() => setGiveUp(true)}>{t('totp.giveUp.open')}</Button></div>
        </Step>
      </ol>
    )
  }
  if (codes === null) {
    return (
      <div className="acct-group">
        <Notice kind="warn">{t('totp.codesUnreadable')}</Notice>
        <div className="acct-actions acct-actions-end"><Button onClick={close}>{t('secret.close')}</Button></div>
      </div>
    )
  }
  return <OnceSecret title={t('recovery.once')} warning={t('recovery.onceWarning')} lines={codes} filename="recovery-codes.txt" doneLabel={t('recovery.saved')} onDone={close} />
}

function DisableBody({ googleOnly, token, onKnown, close }: { googleOnly: boolean; token: string; onKnown: (k: Known) => void; close: () => void }) {
  const { t } = useTranslation('account')
  const { password, required } = useFields()
  const [google, setGoogle] = useState<GoogleProof>()
  const [error, setError] = useState<unknown>(null)
  if (googleOnly && !google) return <>
    {error !== null && <ErrorNotice error={error} />}
    <GoogleButton token={token} reauth={{ action: 'disable', onProof: setGoogle }} />
  </>
  return (
    <OpBody
      testId="totp-disable"
      intro={!googleOnly && <p className="muted">{t('totp.disableBody')}</p>}
      fields={[
        ...(googleOnly ? [] : [password]),
        { name: 'code', label: t('totp.disableCode'), autoComplete: 'one-time-code', check: (v) => (OTP_RE.test(v) || RECOVERY_RE.test(v) ? undefined : t('validate.codeFormat')) },
        { name: 'emailCode', label: t('field.emailCode'), optional: true, hint: t('totp.disableMailHint'), inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) },
      ]}
      submitLabel={t('totp.disable')}
      requiredMessage={required}
      extra={<MailCode token={token} action="totp_disable" />}
      confirm={{ title: t('totp.disableConfirmTitle'), body: t('totp.disableConfirmBody'), confirmLabel: t('totp.disable'), danger: true }}
      run={async (v) => {
        try {
          await totpDisable(token, { google, password: v['password'] ?? '', code: v['code'] ?? '', ...(v['emailCode'] ? { emailCode: v['emailCode'] } : {}) })
          onKnown({ totp: false })
        } catch (err) {
          if (google) { setGoogle(undefined); setError(err) }
          throw err
        }
      }}
      successMessage={t('totp.disabled')}
      onClose={close}
    />
  )
}

/** 一个入口：先选「启用」还是「停用」（不假设当前状态），再进各自原有的表单与确认视图。 */
function ManageBody({ googleOnly, token, onKnown, close }: { googleOnly: boolean; token: string; onKnown: (k: Known) => void; close: () => void }) {
  const { t } = useTranslation('account')
  const [path, setPath] = useState<'choose' | 'enable' | 'disable'>('choose')
  const [started, setStarted] = useState(false)
  const locked = useDialogLocked()
  if (path === 'choose') {
    return (
      <div className="acct-group" data-testid="totp-choose">
        <p className="muted">{t('totp.chooseBody')}</p>
        <div className="acct-actions acct-actions-end">
          <Button variant="primary" onClick={() => setPath('enable')}>{t('totp.choose.enable')}</Button>
          <Button onClick={() => setPath('disable')}>{t('totp.choose.disable')}</Button>
        </div>
      </div>
    )
  }
  return (
    <div className="acct-group">
      {/* 种子或恢复码在屏、请求进行中、绑定已经开始：不给「返回」，否则它会绕过对话框的锁，把秘密丢掉 */}
      {!locked && !started && <div className="acct-actions"><Button size="sm" variant="ghost" onClick={() => setPath('choose')}>{t('totp.back')}</Button></div>}
      {path === 'enable' ? <EnrollBody googleOnly={googleOnly} token={token} onKnown={onKnown} close={close} onStarted={() => setStarted(true)} /> : <DisableBody googleOnly={googleOnly} token={token} onKnown={onKnown} close={close} />}
    </div>
  )
}

export function TotpDialog({ open, onOpenChange, token, onKnown, googleOnly = false }: DialogProps) {
  const { t } = useTranslation('account')
  return (
    <LockDialog open={open} onOpenChange={onOpenChange} title={t('totp.title')}>
      <ManageBody googleOnly={googleOnly} token={token} onKnown={onKnown} close={() => onOpenChange(false)} />
    </LockDialog>
  )
}

function RecoveryBody({ googleOnly, token, onKnown }: { googleOnly: boolean; token: string; onKnown: (k: Known) => void }) {
  const { t } = useTranslation('account')
  const { password, otp, required } = useFields()
  const [google, setGoogle] = useState<GoogleProof>()
  const [remaining, setRemaining] = useState<number | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [codes, setCodes] = useState<string[] | null>(null)
  const [unreadable, setUnreadable] = useState(false)
  const [load, loading] = useAsyncAction(async () => {
    setError(null)
    try {
      const n = await recoveryCodesRemaining(token)
      setRemaining(n)
      onKnown({ recovery: n })
    } catch (e) {
      setRemaining(null)
      setError(e)
    }
  })
  if (unreadable) {
    return (
      <div className="acct-group">
        <Notice kind="warn">{t('recovery.unreadable')}</Notice>
        <div className="acct-actions acct-actions-end"><Button onClick={() => setUnreadable(false)}>{t('secret.close')}</Button></div>
      </div>
    )
  }
  if (codes !== null) {
    return <OnceSecret title={t('recovery.once')} warning={t('recovery.onceWarning')} lines={codes} filename="recovery-codes.txt" doneLabel={t('recovery.saved')} onDone={() => setCodes(null)} />
  }
  return (
    <div className="acct-group" data-testid="recovery">
      <div className="acct-step">
        {error !== null && (isNotEnabled(error) ? <><UnavailableState /><MockHint /></> : <ErrorNotice error={error} onRetry={() => void load()} retrying={loading} />)}
        {remaining !== null && <Notice kind="info">{t('recovery.remaining', { count: remaining })}</Notice>}
        <div className="acct-actions"><Button loading={loading} onClick={() => void load()}>{t('recovery.check')}</Button></div>
      </div>
      {googleOnly && !google ? <GoogleButton token={token} reauth={{ action: 'regenerate', onProof: (proof) => { setError(null); setGoogle(proof) } }} /> : <OpBody
        testId="recovery-regenerate"
        intro={<h3>{t('recovery.regenerateTitle')}</h3>}
        fields={[...(googleOnly ? [] : [password]), otp('code', t('totp.appCode'))]}
        submitLabel={t('recovery.regenerate')}
        requiredMessage={required}
        confirm={{ title: t('recovery.regenerateConfirmTitle'), body: t('recovery.regenerateConfirmBody'), confirmLabel: t('recovery.regenerate') }}
        run={async (v) => {
          try {
            const list = await regenerateRecoveryCodes(token, { google, password: v['password'] ?? '', code: v['code'] ?? '' })
            setRemaining(null)
            if (list === null) { setUnreadable(true); onKnown({}) }
            else { setCodes(list); onKnown({ recovery: list.length }) }
          } catch (err) {
            if (google) setError(err)
            throw err
          } finally { setGoogle(undefined) }
        }}
      />}
    </div>
  )
}

export function RecoveryDialog({ open, onOpenChange, token, onKnown, googleOnly = false }: DialogProps) {
  const { t } = useTranslation('account')
  return (
    <LockDialog open={open} onOpenChange={onOpenChange} title={t('recovery.title')} description={t('recovery.description')}>
      <RecoveryBody googleOnly={googleOnly} token={token} onKnown={onKnown} />
    </LockDialog>
  )
}
