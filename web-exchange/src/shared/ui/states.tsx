// 每个数据区的五种状态（6.7）：加载中（骨架屏）、空、出错（带重试）、数据不可信、本环境未开启。
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Button } from './Button'
import { cx } from './cx'
import { Icon, type IconName } from './Icon'

/** 骨架屏：占住最终内容的位置，不用整页转圈。行高与数据行相同，加载完版面不跳。 */
export function Skeleton({ rows = 3, className }: { rows?: number; className?: string }) {
  const { t } = useTranslation()
  return (
    <div className={cx('ui-skeleton', className)} role="status" aria-label={t('state.loading')}>
      {Array.from({ length: rows }, (_, i) => <span key={i} className="ui-skeleton-row" />)}
    </div>
  )
}

function StateBox({ icon, title, children, role, testId }: { icon: IconName; title: ReactNode; children?: ReactNode; role?: 'alert' | 'status'; testId: string }) {
  return (
    <div className="ui-state" role={role} data-testid={testId}>
      <Icon name={icon} className="ui-state-icon" />
      <p className="ui-state-title">{title}</p>
      {children}
    </div>
  )
}

/** 空态。 */
export function EmptyState({ children }: { children?: ReactNode }) {
  const { t } = useTranslation()
  return <StateBox icon="inbox" title={children ?? t('state.empty')} testId="state-empty" />
}

/** 出错态：带重试；detail 放「详情」（错误码、请求号、服务端原文）。 */
export function ErrorState({ message, detail, onRetry }: { message?: ReactNode; detail?: ReactNode; onRetry?: () => void }) {
  const { t } = useTranslation()
  return (
    <StateBox icon="warn" title={message ?? t('state.error')} role="alert" testId="state-error">
      {detail}
      {onRetry !== undefined && <Button size="sm" onClick={onRetry}>{t('action.retry')}</Button>}
    </StateBox>
  )
}

/** 数据不可信（行情的 stale、available: false）：显示「—」与说明，而不是旧值或 0。 */
export function StaleState({ children }: { children?: ReactNode }) {
  const { t } = useTranslation()
  return (
    <StateBox icon="clock" title={children ?? t('state.stale')} role="status" testId="state-stale">
      <p className="ui-state-hint">{t('state.staleHint')}</p>
    </StateBox>
  )
}

/** 本环境未开启（7.4）：不是报错，也不影响同页其他区块。 */
export function UnavailableState() {
  const { t } = useTranslation()
  return (
    <StateBox icon="ban" title={t('state.unavailable')} testId="state-unavailable">
      <p className="ui-state-hint">{t('state.unavailableHint')}</p>
    </StateBox>
  )
}

/** 数据区的状态。ready 以外的四种由 StateView / Panel / DataTable 统一画。 */
export type DataState =
  | { kind: 'ready' }
  | { kind: 'loading' }
  | { kind: 'empty'; message?: ReactNode }
  | { kind: 'error'; message?: ReactNode; detail?: ReactNode; onRetry?: () => void }
  | { kind: 'stale'; message?: ReactNode }
  | { kind: 'unavailable' }

export const READY: DataState = { kind: 'ready' }
export const LOADING: DataState = { kind: 'loading' }

/** 按状态画：ready 画 children，其余画对应的状态。 */
export function StateView({ state, skeletonRows, children }: { state: DataState; skeletonRows?: number; children: ReactNode }) {
  switch (state.kind) {
    case 'ready':
      return <>{children}</>
    case 'loading':
      return <Skeleton {...(skeletonRows === undefined ? {} : { rows: skeletonRows })} />
    case 'empty':
      return <EmptyState>{state.message}</EmptyState>
    case 'error':
      return <ErrorState message={state.message} detail={state.detail} {...(state.onRetry === undefined ? {} : { onRetry: state.onRetry })} />
    case 'stale':
      return <StaleState>{state.message}</StaleState>
    case 'unavailable':
      return <UnavailableState />
  }
}

export type NoticeKind = 'info' | 'success' | 'warn' | 'danger'
const NOTICE_ICON: Record<NoticeKind, IconName> = { info: 'info', success: 'check', warn: 'warn', danger: 'warn' }

/** 提示条：页内的说明、警告、报错。danger 立即读出（role=alert），其余礼貌读出。 */
export function Notice({ kind = 'info', title, children, action, className }: { kind?: NoticeKind; title?: ReactNode; children?: ReactNode; action?: ReactNode; className?: string }) {
  return (
    <div className={cx('ui-notice', `ui-notice-${kind}`, className)} role={kind === 'danger' ? 'alert' : 'status'}>
      <Icon name={NOTICE_ICON[kind]} className="ui-notice-icon" />
      <div className="ui-notice-text">
        {title !== undefined && <strong>{title}</strong>}
        {children !== undefined && <span>{children}</span>}
      </div>
      {action !== undefined && <div className="ui-notice-action">{action}</div>}
    </div>
  )
}
