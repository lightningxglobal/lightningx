import { PasskeyLogin } from './Passkeys'
import { GoogleButton, type SignIn } from './GoogleButton'
import { grant, read, rust, currentUser, RustError } from '../../api/rust/http'
import { useRef, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useLocation, useNavigate } from 'react-router'
import * as api from '../../api'
import type { Session } from '../../api/session'
import { nextFromSearch, PATHS } from '../../app/paths'
import { BRAND } from '../../shared/brand'
import { CODE, codeOf } from '../../shared/errors/errors'
import { BrandMark, Button, ErrorNotice, Notice, TextInput, useToast } from '../../shared/ui'
import { deferEnter, OTP_RE, passwordBytes, strongPassword, RECOVERY_RE, useScenario } from './common'
import { validateContact } from './contact'
import './account.css'
import './login.css'

// 与服务端规则一致（见 /api/v1/auth/register 的 1001 文案）：用户名 3–32 位字母数字下划线，密码 8–128 位
// 错误是 account 命名空间里的文案键，显示时再取词（界面语言可切换）。
export interface LoginErrors {
  username?: 'validate.usernameRequired' | 'validate.usernameFormat'
  password?: 'validate.passwordRequired' | 'validate.passwordLength' | 'validate.passwordPolicy'
}

export function validateLogin(username: string, password: string): LoginErrors {
  const errors: LoginErrors = {}
  const u = username.trim()
  if (u === '') errors.username = 'validate.usernameRequired'
  else if (rust ? !/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(u) : !/^[A-Za-z0-9_]{3,32}$/.test(u)) errors.username = 'validate.usernameFormat'
  if (password === '') errors.password = 'validate.passwordRequired'
  else if (passwordBytes(password) < 8 || passwordBytes(password) > 128) errors.password = 'validate.passwordLength'
  return errors
}

export type MfaMode = 'code' | 'recovery'

/** 登录第二步的输入：身份验证器 App 的 6 位验证码，或 10 位恢复码（中间可有连字符）；两种分开校验，各给各的提示。 */
export function validateMfaCode(code: string, mode: MfaMode = 'code'): 'validate.codeRequired' | 'validate.otpFormat' | 'validate.recoveryFormat' | undefined {
  if (code === '') return 'validate.codeRequired'
  if (mode === 'code') return OTP_RE.test(code) ? undefined : 'validate.otpFormat'
  return RECOVERY_RE.test(code) ? undefined : 'validate.recoveryFormat'
}

export function Login({ onLogin, initialMode = 'login' }: { onLogin: (s: Session, expiresInS: number) => void; initialMode?: 'login' | 'register' }) {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const { t: th } = useTranslation('home')
  const toast = useToast()
  const navigate = useNavigate()
  const location = useLocation()
  const scenario = useScenario()
  const [mode, setMode] = useState<'login' | 'register'>(initialMode)
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  // 联系方式只存在于组件状态，卸载即清；不写 localStorage。
  const [email, setEmail] = useState('')
  const [phone, setPhone] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const [pending, setPending] = useState(false)
  const [failure, setFailure] = useState<unknown>(null)
  // 第二步：ticket 与验证码只放在组件状态里，不存储、不打印
  const [ticket, setTicket] = useState<string | null>(null)
  const [mfaCode, setMfaCode] = useState('')
  const [mfaMode, setMfaMode] = useState<MfaMode>('code')
  // 第二步要的是哪种码：验证器（totp），或新设备登录时发到邮箱的码（email，功能清单 10.7.7），
  // 新设备选择恢复码时，服务端会追加邮件验证。
  const [factor, setFactor] = useState<api.LoginFactor>('totp')
  const [emailCode, setEmailCode] = useState('')
  const [restarted, setRestarted] = useState(false)
  const registerKey = useRef<string | null>(null)
  const errors = validateLogin(username, password)
  if (mode === 'register' && password && !strongPassword(password)) errors.password = 'validate.passwordPolicy'
  const contactErrors = !rust && mode === 'register' ? validateContact(email, phone) : {}
  const codeError = ticket !== null && submitted ? validateMfaCode(mfaCode, mfaMode) : undefined
  const bothCodes = factor === 'totp_email' && (!rust || mfaMode === 'recovery')
  const emailCodeError = ticket !== null && bothCodes && submitted ? validateMfaCode(emailCode, 'code') : undefined

  const finish = (r: api.Granted, name: string) => {
    registerKey.current = null
    onLogin({ token: r.token, username: name }, r.expiresInS)
  }

  const signedIn = (r: SignIn) => {
    if ('ticket' in r) {
      setTicket(r.ticket)
      setFactor(r.factor)
      setPassword('')
      setMfaCode('')
      setEmailCode('')
      setMfaMode('code')
      setSubmitted(false)
      setPending(false)
      setFailure(null)
    } else finish(grant(r), r.user.email)
  }

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setSubmitted(true)
    setFailure(null)
    setRestarted(false)
    const name = username.trim()
    if (ticket !== null) {
      if (validateMfaCode(mfaCode, mfaMode) !== undefined || (bothCodes && validateMfaCode(emailCode, 'code') !== undefined)) return
      setPending(true)
      try {
        if (rust) {
          const result = await read<SignIn>('auth/login/mfa', undefined, { ticket, code: mfaCode, email_code: emailCode })
          if ('ticket' in result) {
            setTicket(result.ticket)
            setFactor(result.factor)
            setEmailCode('')
            setSubmitted(false)
            setPending(false)
            return
          }
          finish(grant(result), currentUser(result.token))
          return
        }
        finish(await api.loginMfa(ticket, mfaCode.replace(/\s/g, ''), bothCodes ? emailCode.replace(/\s/g, '') : undefined), name)
      } catch (err) {
        if (codeOf(err) === CODE.badLogin || (err instanceof RustError && err.status === 401)) {
          // 第二步的失败一律是同一个 2010（ticket 过期、验证码错、被锁定不区分）：让用户从输入密码重来
          setTicket(null)
          setMfaCode('')
          setEmailCode('')
          setMfaMode('code')
          setPassword('')
          setSubmitted(false)
          setRestarted(true)
        } else {
          setFailure(err)
        }
        setPending(false)
      }
      return
    }
    if (Object.keys(errors).length > 0 || Object.keys(contactErrors).length > 0) return
    setPending(true)
    try {
      if (rust) {
        const auth = await read<SignIn>('auth/' + mode, undefined, { email: name, password })
        if ('ticket' in auth) return signedIn(auth)
        const result = grant(auth)
        if (mode === 'register') {
          deferEnter(() => finish(result, name))
          void navigate(`${PATHS.verifyEmail}?next=${encodeURIComponent(nextFromSearch(location.search))}`, { replace: true })
        } else finish(result, name)
        return
      }
      if (mode === 'register') {
        registerKey.current ??= crypto.randomUUID()
        await api.register(name, password, registerKey.current, { email, phone })
      }
      const r = await api.login(name, password)
      if (r.kind === 'mfa') {
        setTicket(r.ticket)
        setFactor(r.factor)
        setEmailCode('')
        setMfaMode('code')
        setSubmitted(false)
        setPending(false)
        return
      }
      if (mode === 'register') {
        toast({ kind: 'info', title: t('login.registered'), description: t('login.registeredHint') })
        // 注册后直接去验证邮箱（登录页的回跳地址保留，验证完或跳过后回到那里）。会话要等验证页挂上之后才建立：
        // 否则「已登录就离开登录注册页」的守卫会先把人送回原地址（见 common.tsx 的 deferEnter）
        deferEnter(() => finish(r, name))
        void navigate(`${PATHS.verifyEmail}?next=${encodeURIComponent(nextFromSearch(location.search))}`, { replace: true })
      } else {
        finish(r, name)
      }
    } catch (err) {
      setFailure(err)
      setPending(false)
    }
  }

  const register = mode === 'register'
  const mfa = ticket !== null
  const title = mfa ? t('login.submitMfa') : register ? t('login.submitRegister') : t('login.submitLogin')
  const failureScenario = failure instanceof RustError && failure.loginEmailUnavailable
    ? t('google.emailUnavailable')
    : failure === null ? undefined : register && codeOf(failure) === CODE.conflict ? t('error.usernameTaken') : mfa ? scenario(failure) : undefined
  return (
    <div className="login-page exchange-entry">
      <div className="exchange-entry-frame">
        <form className="login-card exchange-entry-form" aria-labelledby="exchange-entry-title" onSubmit={(e) => void submit(e)} noValidate>
          <h1 id="exchange-entry-title">{title}</h1>
          {(mfa || register) && <p className="muted">{mfa ? (factor === 'email' ? t('login.subtitleEmail') : bothCodes ? t(rust ? 'login.recoveryEmail' : 'login.subtitleTotpEmail') : t('login.subtitleMfa')) : t('login.subtitleRegister')}</p>}

          {restarted && <Notice kind="warn">{t('login.mfaRestart')}</Notice>}

          {mfa ? (
            <>
              {/* key 随方式变：切换后输入框重新挂载并自动聚焦 */}
              <TextInput
                key={`${factor}-${mfaMode}`}
                label={factor === 'email' ? t('login.emailCode') : mfaMode === 'code' ? t('login.mfaCode') : t('login.mfaRecovery')}
                hint={factor === 'email' ? t('login.emailHint') : mfaMode === 'code' ? t('login.mfaHint') : t('login.mfaRecoveryHint')}
                value={mfaCode}
                // 粘贴带空格的码（如「123 456」）要去掉空白；输满 6 位直接回车就提交（表单本身的提交）
                onChange={(e) => setMfaCode(e.target.value.replace(/\s+/g, ''))}
                autoComplete={mfaMode === 'code' ? 'one-time-code' : 'off'}
                inputMode={mfaMode === 'code' ? 'numeric' : 'text'}
                error={codeError === undefined ? undefined : t(codeError)}
                autoFocus
              />
              {bothCodes && (
                <TextInput
                  label={t('login.emailCode')}
                  hint={t('login.emailHint')}
                  value={emailCode}
                  onChange={(e) => setEmailCode(e.target.value.replace(/\s+/g, ''))}
                  autoComplete="one-time-code"
                  inputMode="numeric"
                  error={emailCodeError === undefined ? undefined : t(emailCodeError)}
                />
              )}
              {factor !== 'email' && (
                <p className="hint">
                  <button type="button" className="link" onClick={() => { setMfaMode(mfaMode === 'code' ? 'recovery' : 'code'); setMfaCode(''); setSubmitted(false); setFailure(null) }}>
                    {mfaMode === 'code' ? t('login.mfaUseRecovery') : t('login.mfaUseCode')}
                  </button>
                </p>
              )}
            </>
          ) : (
            <>
              <TextInput
                label={t(rust?'login.email':'login.username')}
                value={username}
                onChange={(e) => { registerKey.current = null; setUsername(e.target.value) }}
                autoComplete="username"
                error={submitted && errors.username ? t(rust?'login.email':errors.username) : undefined}
                autoFocus
              />
              <TextInput
                label={t('login.password')}
                type="password"
                value={password}
                onChange={(e) => { registerKey.current = null; setPassword(e.target.value) }}
                autoComplete={register ? 'new-password' : 'current-password'}
                hint={register ? t('validate.passwordPolicy') : undefined}
                error={submitted && errors.password ? t(errors.password) : undefined}
              />
              {register && !rust && (
                <>
                  <TextInput
                    label={t('login.email')}
                    type="text"
                    inputMode="email"
                    required
                    value={email}
                    onChange={(e) => { registerKey.current = null; setEmail(e.target.value) }}
                    autoComplete="email"
                    placeholder={t('login.emailPlaceholder')}
                    error={submitted && contactErrors.email ? t(contactErrors.email) : undefined}
                  />
                  <TextInput
                    label={t('login.phone')}
                    type="text"
                    inputMode="tel"
                    value={phone}
                    onChange={(e) => { registerKey.current = null; setPhone(e.target.value) }}
                    autoComplete="tel"
                    placeholder="+886912345678"
                    error={submitted && contactErrors.phone ? t(contactErrors.phone) : undefined}
                  />
                </>
              )}
            </>
          )}

          {failure !== null && <ErrorNotice error={failure} {...(failureScenario === undefined ? {} : { scenario: failureScenario })} />}

          <Button type="submit" variant="primary" size="lg" wide loading={pending}>
            {pending ? tc('action.pleaseWait') : title}
          </Button>
          {mfa ? (
            <p className="hint">
              <button type="button" className="link" onClick={() => { setTicket(null); setMfaCode(''); setMfaMode('code'); setPassword(''); setFailure(null); setSubmitted(false) }}>{t('login.mfaBack')}</button>
            </p>
          ) : (
            <>
              {rust && !register && <PasskeyLogin onLogin={signedIn} />}
              {rust && <GoogleButton onLogin={signedIn} />}
              {!register && <p className="hint"><Link to={PATHS.resetPassword}>{t('login.forgot')}</Link> · <Link to={PATHS.unfreeze}>{t('unfreeze.link')}</Link></p>}
              <p className="hint">
                {register ? t('login.haveAccount') : t('login.noAccount')}
                <button
                  type="button"
                  className="link"
                  onClick={() => {
                    setMode(register ? 'login' : 'register')
                    setFailure(null)
                    setSubmitted(false)
                  }}
                >
                  {register ? t('login.toLogin') : t('login.toRegister')}
                </button>
              </p>
            </>
          )}
        </form>
        <aside className="exchange-entry-hero" aria-label={BRAND.name}>
          <div className="exchange-entry-art" aria-hidden="true" />
          <div className="exchange-entry-story">
            <div className="exchange-entry-brand"><BrandMark />{BRAND.name}</div>
            <p className="exchange-entry-headline">{th('hero.title')}</p>
            <p className="exchange-entry-summary">{th('hero.subtitle')}</p>
            <Link to={PATHS.markets} className="exchange-entry-markets">{th('live.viewAll')} <span aria-hidden="true">↗</span></Link>
          </div>
        </aside>
      </div>
    </div>
  )
}
