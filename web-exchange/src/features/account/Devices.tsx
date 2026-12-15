// 安全中心的「登入中的裝置」对话框：列出登录会话（一次登录算一个设备：登录时间、来源地址、本设备标记），
// 撤销单个、撤销其余。撤销要重新验证身份（口令，启用了验证器的再加验证码），在同一个对话框里先确认再提交。
// 账户服务不可用或尚未通知其它网关得 9001：结果未知，不当成功，提示重复同一个操作（重试幂等）。
// 不显示地区：今天服务端只给来源地址（IPv4/IPv6 前缀），没有地区。令牌、口令不进任何存储或日志。
import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { listDeviceSessions, revokeDeviceSession, revokeOtherSessions, type DeviceSession } from '../../api/devices'
import { isNotEnabled } from '../../shared/errors/capability'
import { Button, ErrorNotice, LocalTime, Skeleton, Tag, UnavailableState } from '../../shared/ui'
import { LockDialog, OTP_RE } from './common'
import { RowIcon } from './icons'
import { MockHint } from './mock'
import { OpBody, type FieldSpec } from './OpForm'

type Proof = { kind: 'one'; session: DeviceSession } | { kind: 'others' }

function Body({ token, onClose }: { token: string; onClose: () => void }) {
  const { t } = useTranslation('account')
  const [items, setItems] = useState<DeviceSession[] | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [proof, setProof] = useState<Proof | null>(null)
  const [nonce, setNonce] = useState(0)
  const reload = useCallback(() => setNonce((n) => n + 1), [])

  useEffect(() => {
    let alive = true
    setError(null)
    listDeviceSessions(token).then(
      (v) => { if (alive) setItems(v) },
      (e: unknown) => { if (alive) { setItems(null); setError(e) } },
    )
    return () => { alive = false }
  }, [token, nonce])

  if (proof !== null) {
    const fields: FieldSpec[] = [
      { name: 'password', label: t('field.password'), secret: true, autoComplete: 'current-password' },
      { name: 'totp', label: t('field.totp'), optional: true, hint: t('field.totpHint'), autoComplete: 'one-time-code', inputMode: 'numeric', check: (v) => (OTP_RE.test(v) ? undefined : t('validate.codeFormat')) },
    ]
    const one = proof.kind === 'one'
    return (
      <div className="acct-group" data-testid="devices-proof">
        <h3>{one ? t('devices.proofOne') : t('devices.proofOthers')}</h3>
        <OpBody
          testId={one ? 'device-revoke' : 'device-revoke-others'}
          intro={<p className="muted">{t('devices.proofBody')}</p>}
          fields={fields}
          submitLabel={one ? t('devices.revoke') : t('devices.revokeOthers')}
          requiredMessage={t('validate.required')}
          confirm={{ title: one ? t('devices.proofOne') : t('devices.proofOthers'), body: <p>{one ? t('devices.confirmOne', { device: proof.session.device }) : t('devices.confirmOthers')}</p>, confirmLabel: one ? t('devices.revoke') : t('devices.revokeOthers'), danger: true }}
          run={async (v) => {
            const p = { password: v['password'] ?? '', ...(v['totp'] ? { totp: v['totp'] } : {}) }
            if (proof.kind === 'one') await revokeDeviceSession(token, proof.session.id, p)
            else await revokeOtherSessions(token, p)
          }}
          // 1017：这个设备已经不在了（可能刚被登出）；9001：结果未知，不当成功，重复同一个操作即可
          scenarios={{ 1017: t('devices.gone'), 9001: t('devices.unconfirmed') }}
          successMessage={one ? t('devices.done') : t('devices.doneOthers')}
          onSuccess={reload}
          onClose={() => setProof(null)}
        />
        <div className="acct-actions"><Button size="sm" variant="ghost" onClick={() => { setProof(null); reload() }}>{t('devices.back')}</Button></div>
      </div>
    )
  }

  if (error !== null) {
    return isNotEnabled(error) ? <><UnavailableState /><MockHint /></> : <ErrorNotice error={error} onRetry={reload} />
  }
  if (items === null) return <Skeleton rows={3} />
  const others = items.filter((d) => !d.current)
  return (
    <div className="acct-group" data-testid="devices-list">
      <p className="muted">{t('devices.description')}</p>
      {items.length === 0 ? <p className="muted">{t('devices.empty')}</p> : (
        <ul className="acct-devices">
          {items.map((d) => (
            <li key={d.id} className="acct-device" data-testid={`device-${d.id}`}>
              <span className="acct-row-badge"><RowIcon name="laptop" /></span>
              <div className="acct-row-text">
                <strong>{d.device === '' ? t('devices.unknownDevice') : d.device}</strong>
                <span className="muted">
                  {t('devices.source')} <span className="num">{d.source === '' ? t('devices.sourceNone') : d.source}</span>
                </span>
                <span className="muted">
                  {t('devices.loginAt')} {d.loginAtNs === null ? '—' : <LocalTime tsNs={d.loginAtNs} />}
                  {' · '}{t('devices.expiresAt')} {d.expiresAtNs === null ? '—' : <LocalTime tsNs={d.expiresAtNs} />}
                </span>
              </div>
              {d.current ? <Tag tone="accent">{t('devices.current')}</Tag> : <Button size="sm" onClick={() => setProof({ kind: 'one', session: d })}>{t('devices.revoke')}</Button>}
            </li>
          ))}
        </ul>
      )}
      <div className="acct-actions acct-actions-end">
        {others.length === 0 && items.length > 0 && <span className="muted">{t('devices.noOthers')}</span>}
        <Button variant="danger" disabled={others.length === 0} onClick={() => setProof({ kind: 'others' })}>{t('devices.revokeOthers')}</Button>
        <Button onClick={onClose}>{t('secret.close')}</Button>
      </div>
    </div>
  )
}

export function DevicesDialog({ open, onOpenChange, token }: { open: boolean; onOpenChange: (open: boolean) => void; token: string }) {
  const { t } = useTranslation('account')
  return (
    <LockDialog open={open} onOpenChange={onOpenChange} title={t('devices.title')}>
      <Body token={token} onClose={() => onOpenChange(false)} />
    </LockDialog>
  )
}
