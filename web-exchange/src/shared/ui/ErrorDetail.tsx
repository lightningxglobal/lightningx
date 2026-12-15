import { useId, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { canRetry, describeError } from '../errors/errors'
import { Button } from './Button'
import { Notice } from './states'

/** 「详情」：错误码、请求号、服务端原文。默认收起；方便测试用户报问题（6.8）。 */
export function ErrorDetail({ error }: { error: unknown }) {
  const { t } = useTranslation()
  const [open, setOpen] = useState(false)
  const id = useId()
  const view = describeError(error)
  return (
    <div className="ui-error-detail">
      <button type="button" className="ui-link" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        {open ? t('action.hideDetails') : t('action.details')}
      </button>
      {open && (
        <dl id={id} className="ui-error-detail-list">
          {view.code !== null && <><dt>{t('errorDetail.code')}</dt><dd className="num">{view.code}</dd></>}
          {view.requestId !== null && <><dt>{t('errorDetail.requestId')}</dt><dd className="num">{view.requestId}</dd></>}
          {view.serverMessage !== null && <><dt>{t('errorDetail.serverMessage')}</dt><dd lang="zh-Hans">{view.serverMessage}</dd></>}
        </dl>
      )}
    </div>
  )
}

/**
 * 操作失败的提示条：本站文案 + 详情；信封说可以重试（或没拿到信封）且给了 onRetry 时带重试按钮。
 * scenario：对这个场景更具体的说法（已经是文案）。
 */
export function ErrorNotice({ error, scenario, onRetry, retrying = false }: { error: unknown; scenario?: string; onRetry?: () => void; retrying?: boolean }) {
  const { t } = useTranslation()
  const view = describeError(error, scenario)
  return (
    <Notice kind="danger" title={view.message} action={onRetry !== undefined && canRetry(error) ? <Button size="sm" loading={retrying} onClick={onRetry}>{t('action.retry')}</Button> : undefined}>
      <ErrorDetail error={error} />
    </Notice>
  )
}
