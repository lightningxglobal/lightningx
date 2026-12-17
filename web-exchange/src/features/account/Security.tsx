import { Passkeys } from './Passkeys'
import { GoogleButton } from './GoogleButton'
import { useEffect } from 'react'
import {read, rust} from '../../api/rust/http'
// /account/security：专业交易所式的安全中心。页首是标题与「安全等级」概览；主体是设置行（图标、名称、说明、状态、操作）；
// 下面单独一块危险操作。所有表单与确认都在点操作按钮后弹出的对话框里，页面本身没有输入框。
// 今天没有读口告诉页面「邮箱是否已验证」「验证器是否已启用」，所以这两项显示「未知」，只记这次页面里亲眼见到的结果。
// 改密、更换邮箱、退出所有设备、冻结成功后服务端让当前令牌与全部 API Key 一并失效：清会话回登录页，
// 这句后果只写在对应的确认视图里（规划 5.4、6.7）。
import { useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { changeEmail, changePassword, freezeAccount, logoutAll, sendEmailChangeCode } from '../../api/security'
import { PATHS } from '../../app/paths'
import { useSession } from '../../app/session/SessionProvider'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, ErrorNotice, Tag, useToast, type Tone } from '../../shared/ui'
import { LockDialog, OTP_RE, strongPassword, useToken } from './common'
import { normalizeEmail } from './contact'
import { DevicesDialog } from './Devices'
import { NotificationPrefsCard } from './NotificationPrefs'
import { RowIcon, type RowIconName } from './icons'
import { OpBody, OpDialog, type FieldSpec } from './OpForm'
import { recordSecurityKnown, useSecurityKnown } from './securityKnown'
import { RecoveryDialog, TotpDialog, type Known } from './TwoStep'
import { VerifyEmailFlow } from './VerifyEmail'

function FirstPassword({ token, fields, totp, onSaved }: { token: string; fields: FieldSpec[]; totp: boolean; onSaved: () => void }) {
  const { t } = useTranslation('account')
  const [sent, setSent] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [send, sending] = useAsyncAction(async () => {
    setError(null)
    try {
      await read('auth/email/otp/send', token, { action: 'password_set' })
      setSent(true)
    } catch (err) {
      setError(err)
    }
  })
  return <OpBody
    testId="first-password"
    intro={<p>{t('google.passwordHint')}</p>}
    fields={[...fields, {
      name: 'code', label: totp ? t('field.totp') : t('field.emailCode'), inputMode: 'numeric', autoComplete: 'one-time-code',
      check: (v) => OTP_RE.test(v) ? undefined : t('validate.otpFormat'),
    }]}
    extra={!totp && <div className="acct-actions">
      <Button type="button" size="sm" loading={sending} onClick={() => void send()}>{sent ? t('email.resendCode') : t('email.sendCode')}</Button>
      {sent && <span className="muted">{t('email.codeSent')}</span>}
      {error !== null && <ErrorNotice error={error} />}
    </div>}
    requiredMessage={t('validate.required')}
    submitLabel={t('google.setPassword')}
    run={async (v) => {
      await read('auth/google/password', token, { new_password: v['next'], [totp ? 'totp' : 'email_code']: v['code'] })
      onSaved()
    }}
  />
}

type Kind = 'passkeys' | 'firstPassword' | 'devices' | 'password' | 'verify' | 'totp' | 'recovery' | 'email' | 'logoutAll' | 'freeze'
type Status = 'enabled' | 'disabled' | 'unknown'

const TONE: Record<Status, Tone> = { enabled: 'ok', disabled: 'neutral', unknown: 'warn' }

function Row({ icon, name, description, status, statusText, children }: { icon: RowIconName; name: string; description: string; status?: Status; statusText?: string; children: ReactNode }) {
  return (
    <li className="acct-row" data-testid={`row-${icon}`}>
      <span className="acct-row-badge"><RowIcon name={icon} /></span>
      <div className="acct-row-text">
        <strong>{name}</strong>
        <span className="muted">{description}</span>
      </div>
      {status !== undefined && statusText !== undefined && <Tag tone={TONE[status]}>{statusText}</Tag>}
      <div className="acct-row-actions">{children}</div>
    </li>
  )
}

function AntiPhishingRow({ token, passwordSet, totp }: {
  token: string
  passwordSet: boolean | undefined
  totp: boolean | undefined
}) {
  const { t } = useTranslation('account')
  const toast = useToast()
  const [phrase, setPhrase] = useState<string>()
  const [mode, setMode] = useState<'edit' | 'remove'>()
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    if (failed) return
    const controller = new AbortController()
    void read<{ phrase: string }>('auth/anti-phishing', token, undefined, controller.signal)
      .then((result) => { if (!controller.signal.aborted) setPhrase(result.phrase) })
      .catch(() => { if (!controller.signal.aborted) setFailed(true) })
    return () => controller.abort()
  }, [token, failed])
  const status = phrase === undefined ? 'unknown' : phrase ? 'enabled' : 'disabled'
  const disabled = phrase === undefined || !passwordSet || totp === undefined
  const remove = mode === 'remove'
  const title = remove ? t('phrase.remove') : phrase ? t('phrase.change') : t('phrase.setup')
  const fields: FieldSpec[] = []
  if (!remove) fields.push({
    name: 'phrase', label: t('phrase.field'), hint: t('phrase.hint'),
    check: (v) => !v.trim() || new TextEncoder().encode(v.trim()).length > 32 ||
      [...v.trim()].some((c) => c.charCodeAt(0) < 32 || (c.charCodeAt(0) >= 127 && c.charCodeAt(0) <= 159))
      ? t('phrase.invalid') : undefined,
  })
  fields.push({ name: 'password', label: t('password.current'), secret: true, autoComplete: 'current-password' })
  if (totp) fields.push({ name: 'totp', label: t('field.totp'), inputMode: 'numeric', autoComplete: 'one-time-code',
    check: (v) => OTP_RE.test(v) ? undefined : t('validate.codeFormat') })
  return <>
    <Row icon="shield" name={t('phrase.title')} status={status} statusText={t(`status.${status}`)}
      description={passwordSet === false ? t('phrase.needsPassword') : t('phrase.description')}>
      {failed ? <Button onClick={() => setFailed(false)}>{t('phrase.retry')}</Button> : <>
        {phrase && <Button disabled={disabled} onClick={() => setMode('remove')}>{t('phrase.remove')}</Button>}
        <Button disabled={disabled} onClick={() => setMode('edit')}>{phrase ? t('phrase.change') : t('phrase.setup')}</Button>
      </>}
    </Row>
    {mode && <OpDialog open onOpenChange={(v) => { if (!v) setMode(undefined) }} title={title}
      description={remove ? t('phrase.warning') : t('phrase.description')}
      intro={phrase ? <p>{t('phrase.current')} <strong><bdi>{phrase}</bdi></strong></p> : null}
      fields={fields} submitLabel={remove ? t('phrase.remove') : t('phrase.save')}
      requiredMessage={t('validate.required')} testId="anti-phishing"
      run={async (v, key) => {
        const result = await read<{ phrase: string }>('auth/anti-phishing', token,
          { phrase: remove ? '' : v['phrase']?.trim(), password: v['password'], totp: v['totp'] },
          undefined, 'PUT', key)
        setPhrase(result.phrase)
      }}
      onSuccess={() => {
        setMode(undefined)
        toast({ kind: 'success', title: remove ? t('phrase.removed') : t('phrase.saved') })
      }} />}
  </>
}

export function SecurityPage() {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const token = useToken()
  const { logout, session } = useSession()
  const toast = useToast()
  const [open, setOpen] = useState<Kind | null>(null)
  const user = session?.username ?? ''
  const { emailVerified, totp, recovery } = useSecurityKnown(user)
  const [passwordSet, setPasswordSet] = useState<boolean | undefined>(rust ? undefined : true)
  const [linked, setLinked] = useState<boolean>()
  useEffect(() => {
    if (!rust || !token) return
    const controller = new AbortController()
    void read<{ email_verified: boolean; google_linked: boolean; password_set: boolean; totp_enabled: boolean }>('user/profile', token, undefined, controller.signal)
      .then((p) => {
        if (controller.signal.aborted) return
        setLinked(p.google_linked)
        setPasswordSet(p.password_set)
        recordSecurityKnown(user, { emailVerified: p.email_verified, totp: p.totp_enabled })
      }).catch(() => {})
    return () => controller.abort()
  }, [token, user])
  const [mailSent, setMailSent] = useState(false)
  const [mailError, setMailError] = useState<unknown>(null)
  const [sendMail, sendingMail] = useAsyncAction(async () => {
    if (token === null) return
    setMailError(null)
    try {
      await sendEmailChangeCode(token)
      setMailSent(true)
    } catch (e) {
      setMailError(e)
    }
  })
  usePageTitle(tc('nav.security'))
  if (token === null) return null

  const known = (k: Known) => {
    if (k.totp !== undefined) recordSecurityKnown(user, k.totp ? { totp: true } : { totp: false, recovery: undefined })
    if (k.recovery !== undefined) recordSecurityKnown(user, { recovery: k.recovery })
  }
  const dlg = (kind: Kind) => ({ open: open === kind, onOpenChange: (v: boolean) => setOpen(v ? kind : null) })
  const required = t('validate.required')
  const password = (name: string, label = t('field.password')): FieldSpec => ({ name, label, secret: true, autoComplete: 'current-password' })
  const totpField: FieldSpec = { name: 'totp', label: t('field.totp'), optional: true, hint: t('field.totpHint'), autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) }
  const totpOf = (v: Record<string, string>): { totp?: string } => (v['totp'] ? { totp: v['totp'] } : {})
  /** 成功后服务端已让令牌失效：提示一句，清会话回登录页（登出请求得 2009 即算确认）。 */
  const endSession = (title: string) => {
    toast({ kind: 'success', title, description: t('security.relogin') })
    logout()
  }
  const consequence = <p>{t('security.consequence')}</p>

  const status = (v: boolean | undefined): Status => (v === undefined ? 'unknown' : v ? 'enabled' : 'disabled')
  const label = (s: Status) => t(`status.${s}`)
  const newPasswordFields: FieldSpec[] = [
    { name: 'next', hint: t('validate.passwordPolicy'), label: t('password.next'), secret: true, autoComplete: 'new-password', check: (v, all) => (!strongPassword(v) ? t('validate.passwordPolicy') : v === all['current'] ? t('password.same') : undefined) },
    { name: 'again', label: t('password.again'), secret: true, autoComplete: 'new-password', check: (v, all) => (v === all['next'] ? undefined : t('validate.mismatch')) },
  ]
  const googleOnly = rust && passwordSet === false && linked === true && emailVerified === true
  const statuses: Status[] = [status(passwordSet), status(emailVerified), status(totp), recovery === undefined ? 'unknown' : recovery > 0 ? 'enabled' : 'disabled']
  const total = statuses.length
  const set = statuses.filter((s) => s === 'enabled').length
  const unknown = statuses.filter((s) => s === 'unknown').length

  return (
    <main className="acct-main" data-testid="security-page">
      <header className="acct-head">
        <div>
          <h1>{tc('nav.security')}</h1>
          <p className="muted">{t('security.description')}</p>
        </div>
        <div className="acct-level" data-testid="security-level">
          <div className="acct-level-top">
            <span className="muted">{t('security.level')}</span>
            <strong className="num">{t('security.levelValue', { set, total })}</strong>
          </div>
          <div className="acct-level-bar" role="progressbar" aria-label={t('security.level')} aria-valuemin={0} aria-valuemax={total} aria-valuenow={set}>
            {statuses.map((s, i) => <span key={i} className={`acct-seg acct-seg-${s}`} />)}
          </div>
          {unknown > 0 && <span className="muted acct-level-note">{t('security.levelUnknown', { count: unknown })}</span>}
        </div>
      </header>

      {rust && linked === false && <GoogleButton token={token} requireTotp={!!totp} onLinked={() => {
        setLinked(true)
        recordSecurityKnown(user, { emailVerified: true })
      }} />}
      {rust && linked && <p className="muted">{t('google.linked')}</p>}
      <ul className="acct-card" aria-label={tc('nav.security')}>
        <Row icon="lock" name={t('rows.password.name')} description={t('rows.password.desc')} status={status(passwordSet)} statusText={passwordSet ? t('status.set') : label(status(passwordSet))}>
          {passwordSet === false
            ? <Button disabled={!googleOnly} onClick={() => setOpen('firstPassword')}>{t('google.setPassword')}</Button>
            : <Button disabled={passwordSet === undefined} onClick={() => setOpen('password')}>{t('rows.password.action')}</Button>}
        </Row>
        <Row icon="mail" name={t('rows.email.name')} description={t('rows.email.desc')} status={status(emailVerified)} statusText={emailVerified === true ? t('status.verified') : label(status(emailVerified))}>
          <Button disabled={rust && emailVerified === true} onClick={() => setOpen('verify')}>{t('rows.email.action')}</Button>
        </Row>
        <Row icon="shield" name={t('rows.totp.name')} description={t('rows.totp.desc')} status={status(totp)} statusText={label(status(totp))}>
          <Button disabled={rust && (!emailVerified || (!passwordSet && !googleOnly))} onClick={() => setOpen('totp')}>{t('rows.totp.manage')}</Button>
        </Row>
        <Row icon="recovery" name={t('rows.recovery.name')} description={t('rows.recovery.desc')} status={recovery === undefined ? 'unknown' : recovery > 0 ? 'enabled' : 'disabled'} statusText={recovery === undefined ? label('unknown') : t('rows.recovery.count', { count: recovery })}>
          <Button disabled={rust && !totp} onClick={() => setOpen('recovery')}>{t('rows.recovery.action')}</Button>
        </Row>
        {rust && <>
          <AntiPhishingRow key={token} token={token} passwordSet={passwordSet} totp={totp} />
          <Row icon="key" name={t('passkeys.title')} description={t('passkeys.description')}>
            <Button disabled={!emailVerified || totp === undefined} onClick={() => setOpen('passkeys')}>{t('passkeys.manage')}</Button>
          </Row>
          <Row icon="laptop" name={t('history.title')} description={t('history.description')}>
            <Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.securityHistory}>{t('history.view')}</Link>
          </Row>
        </>}
        <Row icon="laptop" name={t('devices.row.name')} description={t('devices.row.desc')}>
          <Button onClick={() => setOpen('devices')}>{t('devices.row.action')}</Button>
        </Row>
        <Row icon="at" name={t('rows.changeEmail.name')} description={t('rows.changeEmail.desc')}>
          <Button disabled={rust && !passwordSet} onClick={() => setOpen('email')}>{t('rows.changeEmail.action')}</Button>
        </Row>
        <Row icon="key" name={t('rows.apiKeys.name')} description={t('rows.apiKeys.desc')}>
          <Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.apiKeys}>{t('rows.apiKeys.action')}</Link>
        </Row>
      </ul>

      <NotificationPrefsCard token={token} />

      <section className="acct-card acct-danger" aria-labelledby="acct-danger-title" data-testid="danger-zone">
        <h2 id="acct-danger-title">{t('danger.title')}</h2>
        <ul>
          <Row icon="devices" name={t('logoutAll.title')} description={t('logoutAll.description')}>
            <Button className="acct-danger-btn" onClick={() => setOpen('logoutAll')}>{t('logoutAll.submit')}</Button>
          </Row>
          <Row icon="freeze" name={t('freeze.title')} description={t('freeze.description')}>
            <Button disabled={rust && !passwordSet} className="acct-danger-btn" onClick={() => setOpen('freeze')}>{t('freeze.submit')}</Button>
          </Row>
        </ul>
      </section>

      {rust && open === 'passkeys' && <LockDialog {...dlg('passkeys')} title={t('passkeys.title')}>
        <Passkeys key={token} token={token} totp={!!totp} />
      </LockDialog>}
      {googleOnly && <LockDialog {...dlg('firstPassword')} title={t('google.setPassword')}>
        <FirstPassword key={token} token={token} fields={newPasswordFields} totp={!!totp} onSaved={() => {
          setOpen(null)
          setPasswordSet(true)
          toast({ kind: 'success', title: t('google.passwordSaved') })
        }} />
      </LockDialog>}

      <OpDialog
        {...dlg('password')}
        title={t('password.title')}
        fields={[
          password('current', t('password.current')),
          ...newPasswordFields,
          totpField,
        ]}
        submitLabel={t('password.submit')}
        requiredMessage={required}
        testId="change-password"
        confirm={{ title: t('password.confirmTitle'), body: consequence, confirmLabel: t('password.submit') }}
        run={async (v) => { await changePassword(token, { currentPassword: v['current'] ?? '', newPassword: v['next'] ?? '', ...totpOf(v) }); endSession(t('password.done')) }}
      />

      <LockDialog {...dlg('verify')} title={t('title.verifyEmail')} description={t('verify.description')}>
        <VerifyEmailFlow token={token} onVerified={() => recordSecurityKnown(user, { emailVerified: true })} onClose={() => setOpen(null)} />
      </LockDialog>

      <DevicesDialog {...dlg('devices')} token={token} />
      <TotpDialog {...dlg('totp')} googleOnly={googleOnly} token={token} onKnown={known} />
      <RecoveryDialog {...dlg('recovery')} googleOnly={googleOnly} token={token} onKnown={known} />

      <OpDialog
        {...dlg('email')}
        title={t('email.title')}
        description={t('email.description')}
        testId="change-email"
        fields={[
          { name: 'newEmail', label: t('email.new'), autoComplete: 'email', inputMode: 'email', check: (v) => (normalizeEmail(v) === null ? t('validate.emailFormat') : undefined) },
          password('password'),
          totpField,
          { name: 'emailCode', label: t('field.emailCode'), optional: true, hint: t('email.codeHint'), inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) },
        ]}
        submitLabel={t('email.submit')}
        requiredMessage={required}
        extra={(
          <div className="acct-actions">
            <Button size="sm" loading={sendingMail} onClick={() => void sendMail()}>{mailSent ? t('email.resendCode') : t('email.sendCode')}</Button>
            {mailSent && <span className="muted">{t('email.codeSent')}</span>}
            {mailError !== null && <ErrorNotice error={mailError} />}
          </div>
        )}
        confirm={{ title: t('email.confirmTitle'), body: <>{consequence}<p>{t('email.unverifiedAfter')}</p></>, confirmLabel: t('email.submit') }}
        run={async (v) => { await changeEmail(token, { newEmail: normalizeEmail(v['newEmail'] ?? '') ?? '', password: v['password'] ?? '', ...totpOf(v), ...(v['emailCode'] ? { emailCode: v['emailCode'] } : {}) }); endSession(t('email.done')) }}
      />

      <OpDialog
        {...dlg('logoutAll')}
        title={t('logoutAll.title')}
        description={t('logoutAll.description')}
        testId="logout-all"
        fields={[password('password'), totpField]}
        submitLabel={t('logoutAll.submit')}
        requiredMessage={required}
        confirm={{ title: t('logoutAll.confirmTitle'), body: consequence, confirmLabel: t('logoutAll.submit') }}
        run={async (v) => { await logoutAll(token, { password: v['password'] ?? '', ...totpOf(v) }); endSession(t('logoutAll.done')) }}
      />

      <OpDialog
        {...dlg('freeze')}
        title={t('freeze.title')}
        description={t('freeze.description')}
        testId="freeze"
        fields={[password('password'), totpField]}
        submitLabel={t('freeze.submit')}
        requiredMessage={required}
        confirm={{ title: t('freeze.confirmTitle'), body: <>{consequence}<p>{t('freeze.confirmBody')}</p></>, confirmLabel: t('freeze.submit'), danger: true }}
        run={async (v) => { await freezeAccount(token, { password: v['password'] ?? '', ...totpOf(v) }); endSession(t('freeze.done')) }}
      />
    </main>
  )
}
