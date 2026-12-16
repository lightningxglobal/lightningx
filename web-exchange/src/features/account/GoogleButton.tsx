import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { read, RustError } from '../../api/rust/http'
import { TextInput } from '../../shared/ui'

interface Identity {
  initialize(options: { client_id: string; nonce: string; callback: (data: { credential: string }) => void }): void
  renderButton(node: HTMLElement, options: { theme: string; size: string }): void
}
type Challenge = { client_id: string; nonce: string; browser: string }
export type SignIn = { ticket: string; factor: 'email' | 'totp' | 'totp_email' } | { token: string; user: { email: string } }

function identity(): Promise<Identity> {
  const sdk = () => (window as Window & { google?: { accounts: { id: Identity } } }).google?.accounts.id
  const existing = sdk()
  if (existing) return Promise.resolve(existing)
  return new Promise((resolve, reject) => {
    const script = document.createElement('script')
    script.src = 'https://accounts.google.com/gsi/client'
    script.onload = () => sdk() ? resolve(sdk()!) : reject(new Error('Google unavailable'))
    script.onerror = reject
    document.head.append(script)
  })
}

export function GoogleButton({ token, onLogin, onLinked, requireTotp }: { token?: string; requireTotp?: boolean; onLogin?: (grant: SignIn) => void; onLinked?: () => void }) {
  const { t } = useTranslation('account')
  const node = useRef<HTMLDivElement>(null)
  const password = useRef('')
  const factor = useRef<HTMLInputElement>(null)
  const [value, setValue] = useState('')
  const [message, setMessage] = useState('')
  const [busy, setBusy] = useState(false)
  const path = token ? 'auth/google/link' : 'auth/google'
  useEffect(() => {
    const target = node.current
    return () => { password.current = ''; target?.replaceChildren() }
  }, [token])
  async function start() {
    const target = node.current
    if (!target || busy) return
    target.replaceChildren()
    setBusy(true)
    setMessage('')
    try {
      const { client_id, nonce, browser } = await read<Challenge>(path + '/nonce', token, {})
      const sdk = await identity()
      if (node.current !== target) return
      const callback = async ({ credential }: { credential: string }) => {
        if (node.current !== target) return
        target.replaceChildren()
        setBusy(true)
        const proof = password.current
        password.current = ''
        setValue('')
        try {
          if (token) {
            await read(path, token, { credential, browser, password: proof, totp: factor.current?.value })
            onLinked?.()
          } else {
            const result = await read<SignIn>(path, undefined, { credential, browser })
            if (node.current === target) onLogin?.(result)
          }
        } catch (e) {
          setMessage(!token && e instanceof RustError && e.status === 409
            ? 'Sign in with your password first, then link Gmail in Account Security.'
            : 'Google verification failed. Please try again.')
        } finally {
          setBusy(false)
        }
      }
      sdk.initialize({ client_id, nonce, callback })
      sdk.renderButton(target, { theme: 'outline', size: 'large' })
    } catch {
      setMessage('Google sign-in is unavailable.')
    } finally {
      setBusy(false)
    }
  }
  return <div>
    {token && <TextInput type="password" label={t('field.password')} value={value} onChange={(e) => { node.current?.replaceChildren(); password.current = e.target.value; setValue(e.target.value) }} autoComplete="current-password" />}
    {requireTotp && <label>{t('field.totp')}<input ref={factor} autoComplete="one-time-code" inputMode="numeric" /></label>}
    <button type="button" className="link" disabled={busy || (!!token && !value)} onClick={() => void start()}>
      {token ? 'Link Gmail' : 'Continue with Gmail'}
    </button>
    <div ref={node} />
    {message && <p role="alert">{message}</p>}
  </div>
}
