// /account/api-keys：顶部「创建 API 金鑰」主按钮（对话框里粘贴公钥或在浏览器生成 Ed25519 密钥对），下面是金鑰表格
// （手机上改成卡片），撤销在确认对话框里。上传的只有公钥；生成的私钥只在创建成功后显示、下载一次，不进任何存储（规划 5.4）。
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { API_KEY_SCOPES, createApiKey, listApiKeys, normalizeAllowlist, revokeApiKey, type ApiKey, type ApiKeyScope } from '../../api/apikeys'
import { useRemote } from '../../app/data/useRemote'
import { isNotEnabled } from '../../shared/errors/capability'
import { CODE, codeOf } from '../../shared/errors/errors'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { useBreakpoint } from '../../shared/hooks/useBreakpoint'
import { useForm } from '../../shared/hooks/useForm'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, Checkbox, ConfirmDialog, DataTable, ErrorNotice, Icon, LocalTime, Notice, Tabs, Tag, TextInput, UnavailableState, type Column } from '../../shared/ui'
import { LockDialog, OnceSecret, OTP_RE, useDialogLock, useScenario, useToken } from './common'
import { ed25519Supported, generateEd25519, PUBLIC_KEY_RE, type GeneratedKeyPair } from './keygen'
import { MockHint } from './mock'

type Mode = 'paste' | 'generate'

interface Values {
  mode: Mode
  publicKey: string
  label: string
  ips: string
  read: boolean
  trade: boolean
  transfer: boolean
  password: string
  totp: string
}

const INITIAL: Values = { mode: 'paste', publicKey: '', label: '', ips: '', read: true, trade: false, transfer: false, password: '', totp: '' }
const pemName = (id: string): string => (id === '' ? 'api-key.pem' : `api-key-${id}.pem`)

interface Created { key: ApiKey; privateKeyPem: string | null }

/** 创建对话框的内容：关闭对话框即卸载，已填的口令与生成的私钥一并丢掉。 */
function CreateBody({ token, onCreated, onClose }: { token: string; onCreated: () => void; onClose: () => void }) {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const scenario = useScenario()
  const [supported, setSupported] = useState<boolean | null>(null)
  const [pair, setPair] = useState<GeneratedKeyPair | null>(null)
  const [genError, setGenError] = useState(false)
  const [created, setCreated] = useState<Created | null>(null)
  useEffect(() => {
    let alive = true
    void ed25519Supported().then((v) => { if (alive) setSupported(v) })
    return () => { alive = false }
  }, [])
  const form = useForm<Values, Partial<Record<keyof Values, string>>>({
    initial: INITIAL,
    validate: (v) => {
      const e: Partial<Record<keyof Values, string>> = {}
      const key = v.publicKey.trim()
      if (key === '') e.publicKey = v.mode === 'generate' ? t('keys.generateFirst') : t('validate.required')
      else if (!PUBLIC_KEY_RE.test(key)) e.publicKey = t('keys.publicKeyFormat')
      if (!v.read && !v.trade && !v.transfer) e.read = t('keys.scopeRequired')
      if (Array.from(v.label).length > 64) e.label = t('keys.labelLength')
      const ips = normalizeAllowlist(v.ips)
      if (!ips.ok) e.ips = t(`keys.ip.${ips.error}`)
      if (v.password === '') e.password = t('validate.required')
      if (!OTP_RE.test(v.totp)) e.totp = v.totp === '' ? t('validate.required') : t('validate.otpFormat')
      return e
    },
    submit: async (v, idempotencyKey) => {
      const scope = API_KEY_SCOPES.filter((s: ApiKeyScope) => v[s])
      const key = await createApiKey(token, { publicKey: v.publicKey.trim(), scope, ipAllowlist: (() => { const r = normalizeAllowlist(v.ips); return r.ok ? r.list : [] })(), label: v.label, password: v.password, totp: v.totp }, idempotencyKey)
      setCreated({ key, privateKeyPem: v.mode === 'generate' ? (pair?.privateKeyPem ?? null) : null })
      setPair(null)
      onCreated()
    },
  })
  // 生成的公钥并进表单的值：重新生成就是内容变了，useForm 会换新的幂等键（上一把的重试不会复用旧键）
  const [generate, generating] = useAsyncAction(async () => {
    setGenError(false)
    try {
      const next = await generateEd25519()
      setPair(next)
      form.set({ publicKey: next.publicKey })
    } catch {
      setGenError(true)
    }
  })
  useDialogLock(form.pending) // 请求进行中不让对话框被关掉
  const { succeeded, reset } = form
  useEffect(() => { if (succeeded) reset() }, [succeeded, reset]) // 口令与验证码不留在界面里

  if (created !== null) {
    return (
      <div className="acct-group" data-testid="key-created">
        <Notice kind="success" title={t('keys.created')}>{created.key.keyId === '' ? t('keys.createdNoId') : t('keys.createdBody', { id: created.key.keyId })}</Notice>
        {created.privateKeyPem !== null
          ? <OnceSecret title={t('keys.privateOnce')} warning={t('keys.privateWarning')} lines={created.privateKeyPem.split('\n')} filename={pemName(created.key.keyId)} onDone={onClose} />
          : <div className="acct-actions acct-actions-end"><Button variant="primary" onClick={onClose}>{t('keys.dismiss')}</Button></div>}
      </div>
    )
  }

  const failure = form.failure
  const scenarioText = failure === null ? undefined : codeOf(failure) === CODE.conflict ? t('keys.conflict') : scenario(failure)
  const modeItems: { value: Mode; label: string }[] = [{ value: 'paste', label: t('keys.modePaste') }, ...(supported === true ? [{ value: 'generate' as const, label: t('keys.modeGenerate') }] : [])]
  return (
    <form className="acct-form" data-testid="key-form" noValidate onSubmit={form.onSubmit}>
      <Tabs<Mode> label={t('keys.mode')} variant="segment" value={form.values.mode} onChange={(mode) => form.set({ mode, publicKey: mode === 'generate' ? (pair?.publicKey ?? '') : '' })} items={modeItems} />
      {supported === false && <p className="muted">{t('keys.noWebCrypto')}</p>}
      {form.values.mode === 'paste' ? (
        <TextInput label={t('keys.publicKey')} hint={t('keys.publicKeyHint')} value={form.values.publicKey} onChange={(e) => form.set({ publicKey: e.target.value })} error={form.showErrors ? form.errors.publicKey : undefined} autoComplete="off" spellCheck={false} />
      ) : (
        <div className="acct-step">
          <p className="muted">{t('keys.generateBody')}</p>
          {pair !== null && <pre className="acct-secret-text num" aria-label={t('keys.publicKey')} data-testid="generated-public-key">{pair.publicKey}</pre>}
          {form.showErrors && form.errors.publicKey !== undefined && <em className="ui-field-error">{form.errors.publicKey}</em>}
          {genError && <Notice kind="danger">{t('keys.generateFailed')}</Notice>}
          <div className="acct-actions"><Button loading={generating} disabled={form.pending} onClick={() => void generate()}>{pair === null ? t('keys.generate') : t('keys.regenerate')}</Button></div>
        </div>
      )}
      <TextInput label={`${t('keys.label')} (${t('field.optional')})`} value={form.values.label} onChange={(e) => form.set({ label: e.target.value })} error={form.showErrors ? form.errors.label : undefined} autoComplete="off" />
      <fieldset className="ui-form-section">
        <legend>{t('keys.scopeTitle')}</legend>
        {API_KEY_SCOPES.map((s) => <Checkbox key={s} label={t(`keys.scopeLabel.${s}`)} checked={form.values[s]} onChange={(v) => form.set({ [s]: v } as Partial<Values>)} />)}
        {form.showErrors && form.errors.read !== undefined && <em className="ui-field-error">{form.errors.read}</em>}
      </fieldset>
      <TextInput label={`${t('keys.ips')} (${t('field.optional')})`} hint={t('keys.ipsHint')} value={form.values.ips} onChange={(e) => form.set({ ips: e.target.value })} error={form.showErrors ? form.errors.ips : undefined} autoComplete="off" />
      <TextInput label={t('field.password')} type="password" autoComplete="current-password" value={form.values.password} onChange={(e) => form.set({ password: e.target.value })} error={form.showErrors ? form.errors.password : undefined} />
      <TextInput label={t('field.totp')} inputMode="numeric" hint={t('keys.totpHint')} autoComplete="one-time-code" value={form.values.totp} onChange={(e) => form.set({ totp: e.target.value })} error={form.showErrors ? form.errors.totp : undefined} />
      {failure !== null && (isNotEnabled(failure) ? <UnavailableState /> : <ErrorNotice error={failure} {...(scenarioText === undefined ? {} : { scenario: scenarioText })} />)}
      <div className="acct-actions acct-actions-end">
        <Button disabled={form.pending} onClick={onClose}>{tc('action.cancel')}</Button>
        <Button type="submit" variant="primary" loading={form.pending}>{t('keys.create')}</Button>
      </div>
    </form>
  )
}

export function ApiKeysPage() {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const token = useToken()
  const scenario = useScenario()
  const narrow = useBreakpoint() === 'narrow'
  usePageTitle(tc('nav.apiKeys'))
  const list = useRemote(token === null ? null : () => listApiKeys(token), [token], { capability: 'api-keys' })
  const [creating, setCreating] = useState(false)
  const [revoking, setRevoking] = useState<ApiKey | null>(null)
  const [revokeTotp, setRevokeTotp] = useState('')
  const [invalidCode, setInvalidCode] = useState(false)
  const [revokeError, setRevokeError] = useState<unknown>(null)
  const [revoke, revokingNow] = useAsyncAction(async () => {
    if (token === null || revoking === null) return
    setRevokeError(null)
    if (!OTP_RE.test(revokeTotp)) { setInvalidCode(true); return }
    try {
      await revokeApiKey(token, revoking.keyId, revokeTotp)
      setRevoking(null)
      setRevokeTotp('')
      list.reload()
    } catch (e) {
      setRevokeError(e)
    }
  })
  if (token === null) return null

  const askRevoke = (k: ApiKey) => { setInvalidCode(false); setRevokeError(null); setRevokeTotp(''); setRevoking(k) }
  const scopes = (k: ApiKey) => <span className="acct-tags">{k.scope.map((s) => <Tag key={s} tone={s === 'transfer' ? 'warn' : s === 'trade' ? 'accent' : 'neutral'}>{t(`keys.scope.${s}`)}</Tag>)}</span>
  const ips = (k: ApiKey) => (k.ipAllowlist.length === 0 ? t('keys.anyIp') : k.ipAllowlist.join(', '))
  const statusTag = (k: ApiKey) => (k.revoked ? <Tag tone="neutral">{t('keys.revoked')}</Tag> : <Tag tone="ok">{t('keys.active')}</Tag>)
  const columns: Column<ApiKey>[] = [
    { key: 'label', header: t('keys.col.label'), align: 'left', render: (k) => <span className="acct-key-name"><strong>{k.label ?? tc('state.dash')}</strong><span className="muted num">{k.keyId}</span></span> },
    { key: 'scope', header: t('keys.col.scope'), align: 'left', render: scopes },
    { key: 'ips', header: t('keys.col.ips'), align: 'left', render: ips },
    { key: 'created', header: t('keys.col.created'), align: 'left', render: (k) => (k.createdAtNs === null ? tc('state.dash') : <LocalTime tsNs={k.createdAtNs} />) },
    { key: 'status', header: t('keys.col.status'), align: 'left', render: statusTag },
    { key: 'act', header: <span className="sr-only">{t('keys.col.actions')}</span>, align: 'right', render: (k) => (k.revoked ? null : <Button size="sm" onClick={() => askRevoke(k)}>{t('keys.revoke')}</Button>) },
  ]
  const rows = list.data ?? []
  const createButton = <Button variant="primary" onClick={() => setCreating(true)}>{t('keys.createTitle')}</Button>

  let body
  if (list.state.kind === 'unavailable') body = <><UnavailableState /><MockHint /></>
  else if (list.state.kind === 'ready' && rows.length === 0) {
    body = (
      <div className="acct-empty" data-testid="keys-empty">
        <span className="acct-empty-badge"><Icon name="inbox" /></span>
        <strong>{t('keys.empty')}</strong>
        <p className="muted">{t('keys.emptyBody')}</p>
        {createButton}
      </div>
    )
  } else if (narrow && list.state.kind === 'ready') {
    body = (
      <ul className="acct-key-cards">
        {rows.map((k) => (
          <li key={k.keyId} className="acct-key-card">
            <div className="acct-key-card-top"><strong>{k.label ?? tc('state.dash')}</strong>{statusTag(k)}</div>
            <span className="muted num">{k.keyId}</span>
            {scopes(k)}
            <dl>
              <div><dt>{t('keys.col.ips')}</dt><dd>{ips(k)}</dd></div>
              <div><dt>{t('keys.col.created')}</dt><dd>{k.createdAtNs === null ? tc('state.dash') : <LocalTime tsNs={k.createdAtNs} />}</dd></div>
            </dl>
            {!k.revoked && <Button size="sm" wide onClick={() => askRevoke(k)}>{t('keys.revoke')}</Button>}
          </li>
        ))}
      </ul>
    )
  } else body = <DataTable label={t('keys.listTitle')} columns={columns} rows={rows} rowKey={(k) => k.keyId} state={list.state} emptyMessage={t('keys.empty')} />

  return (
    <main className="acct-main" data-testid="apikeys-page">
      <header className="acct-head">
        <div>
          <h1>{tc('nav.apiKeys')}</h1>
          <p className="muted">{t('keys.description')}</p>
        </div>
        {list.state.kind !== 'unavailable' && rows.length > 0 && createButton}
      </header>

      <section className="acct-card acct-keys" data-testid="key-list" aria-label={t('keys.listTitle')}>{body}</section>

      <LockDialog open={creating} onOpenChange={setCreating} title={t('keys.createTitle')}>
        <CreateBody token={token} onCreated={list.reload} onClose={() => setCreating(false)} />
      </LockDialog>

      <ConfirmDialog
        open={revoking !== null}
        onOpenChange={(v) => { if (!revokingNow && !v) setRevoking(null) }}
        title={t('keys.revokeTitle')}
        confirmLabel={t('keys.revoke')}
        danger
        pending={revokingNow}
        onConfirm={() => void revoke()}
      >
        <p>{t('keys.revokeBody', { id: revoking?.keyId ?? '' })}</p>
        <TextInput label={t('field.totp')} hint={t('keys.totpHint')} inputMode="numeric" autoComplete="one-time-code"
          value={revokeTotp} onChange={(e) => { setInvalidCode(false); setRevokeTotp(e.target.value) }}
          error={invalidCode ? t(revokeTotp === '' ? 'validate.required' : 'validate.otpFormat') : undefined} />
        {revokeError !== null && <ErrorNotice error={revokeError} {...(scenario(revokeError) === undefined ? {} : { scenario: scenario(revokeError) as string })} />}
      </ConfirmDialog>
    </main>
  )
}
