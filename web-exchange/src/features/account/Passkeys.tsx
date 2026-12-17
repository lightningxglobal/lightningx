import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { read, RustError } from '../../api/rust/http'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { Button, ErrorNotice, Notice, TextInput } from '../../shared/ui'
import { OTP_RE } from './common'
import type { SignIn } from './GoogleButton'

type Challenge<T> = { ticket: string; options: { publicKey: T } }
type Key = { name: string; id: string; created_at: string; last_used: string | null }
type Keys = { enabled: boolean; keys: Key[] }

function supported() {
  return typeof PublicKeyCredential !== 'undefined' &&
    typeof PublicKeyCredential.parseCreationOptionsFromJSON === 'function' &&
    typeof PublicKeyCredential.parseRequestOptionsFromJSON === 'function'
}

export function PasskeyLogin({ onLogin }: { onLogin: (r: SignIn) => void }) {
  const { t } = useTranslation('account')
  const [error, setError] = useState('')
  const [login, busy] = useAsyncAction(async () => {
    setError('')
    try {
      const r = await read<Challenge<PublicKeyCredentialRequestOptionsJSON>>('auth/passkeys/login/start', undefined, {})
      const publicKey = PublicKeyCredential.parseRequestOptionsFromJSON(r.options.publicKey)
      const key = await navigator.credentials.get({ publicKey })
      if (key instanceof PublicKeyCredential) {
        onLogin(await read<SignIn>('auth/passkeys/login/finish', undefined, { ticket: r.ticket, credential: key.toJSON() }))
      }
    } catch (e) {
      setError(e instanceof RustError && e.status === 404 ? t('passkeys.disabled') : t('passkeys.failed'))
    }
  })
  if (!supported()) return null
  return <>
    <Button type="button" wide loading={busy} onClick={() => void login()}>{t('passkeys.login')}</Button>
    {error && <Notice kind="warn">{error}</Notice>}
  </>
}

export function Passkeys({ token, totp }: { token: string; totp: boolean }) {
  const { t } = useTranslation('account')
  const [data, setData] = useState<Keys>()
  const [name, setName] = useState('')
  const [rename, setRename] = useState(false)
  const [operation, setOperation] = useState<string>()
  const [code, setCode] = useState('')
  const [error, setError] = useState<unknown>()
  const [sent, setSent] = useState(false)
  const [reload, setReload] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    void read<Keys>('auth/passkeys', token, undefined, controller.signal).then(setData).catch((e: unknown) => {
      if (!controller.signal.aborted) setError(e)
    })
    return () => controller.abort()
  }, [token, reload])
  const select = (id?: string, label?: string) => {
    setRename(label !== undefined)
    setName(label ?? '')
    setCode('')
    setSent(false)
    setError(undefined)
    setOperation(id)
  }
  const adding = operation === 'add'
  const [submit, pending] = useAsyncAction(async (send: boolean) => {
    setError(undefined)
    try {
      if (send) {
        await read('auth/email/otp/send', token, { action: adding ? 'passkey_add' : 'passkey_remove' })
        setSent(true)
        return
      }
      if (rename) {
        await read('auth/passkeys', token, { id: operation, name }, undefined, 'PATCH')
      } else if (adding) {
        const r = await read<Challenge<PublicKeyCredentialCreationOptionsJSON>>('auth/passkeys/register/start', token, {})
        const publicKey = PublicKeyCredential.parseCreationOptionsFromJSON(r.options.publicKey)
        const key = await navigator.credentials.create({ publicKey })
        if (!(key instanceof PublicKeyCredential)) return
        await read('auth/passkeys/register/finish', token, { ticket: r.ticket, credential: key.toJSON(), code, name })
      } else {
        await read('auth/passkeys', token, { id: operation, code }, undefined, 'DELETE')
      }
      select()
      setReload((n) => n + 1)
    } catch (e) {
      setError(e)
    }
  })
  return <div className="acct-group">
    {error !== undefined && <ErrorNotice error={error} />}
    {data && (!data.enabled || !supported()) && <Notice kind="warn">{t('passkeys.disabled')}</Notice>}
    {data?.keys.map((key) => <div className="acct-step" key={key.id}>
      <strong><bdi>{key.name || t('passkeys.name')}</bdi> #{key.id}</strong>
      <p>{t('passkeys.created')} {new Date(key.created_at).toLocaleString()}</p>
      {key.last_used && <p>{t('passkeys.used')} {new Date(key.last_used).toLocaleString()}</p>}
      {!key.last_used && <p>{t('passkeys.unused')}</p>}
      {!operation && <Button onClick={() => select(key.id, key.name)}>{t('passkeys.rename')}</Button>}
      {!operation && <Button onClick={() => select(key.id)}>{t('passkeys.remove')}</Button>}
    </div>)}
    {operation ? <>
      {(adding || rename) && <TextInput label={t('passkeys.label')} value={name} autoComplete="off" onChange={(e) => setName(e.target.value)} />}
      {!rename && <>
      <Notice kind="warn">{t('passkeys.warning')}</Notice>
      <TextInput label={totp ? t('field.totp') : t('field.emailCode')} value={code} inputMode="numeric" autoComplete="one-time-code" onChange={(e) => setCode(e.target.value)} />
      {!totp && <Button disabled={pending} onClick={() => void submit(true)}>{sent ? t('email.resendCode') : t('email.sendCode')}</Button>}
      </>}
      <div className="acct-actions">
        <Button disabled={pending} onClick={() => select()}>{t('passkeys.cancel')}</Button>
        <Button variant="primary" loading={pending} disabled={(!rename && !OTP_RE.test(code)) || [...name.trim()].length > 64} onClick={() => void submit(false)}>
          {rename ? t('passkeys.save') : adding ? t('passkeys.add') : t('passkeys.remove') + ' #' + operation}
        </Button>
      </div>
    </> : data?.enabled && supported() && <Button onClick={() => select('add')}>{t('passkeys.add')}</Button>}
  </div>
}
