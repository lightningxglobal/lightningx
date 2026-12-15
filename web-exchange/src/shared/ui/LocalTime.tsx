import { useTranslation } from 'react-i18next'
import { dateFromNs, formatLocalDateTime, formatLocalDateTimeMs, formatUtcDateTime, zoneLabel } from '../format/time'

/**
 * 一个时刻：按用户本地时区显示，悬停给出 UTC 时间（6.7）。
 * ms 为真时显示到毫秒（毫秒以下截断）。
 * 表格里时区写在表头（`${列名} (${zoneLabel()})`），单独出现时用 showZone 把时区跟在后面。
 */
export function LocalTime({ tsNs, showZone = false, ms = false }: { tsNs: bigint; showZone?: boolean; ms?: boolean }) {
  const { t } = useTranslation()
  return (
    <time className="num" dateTime={dateFromNs(tsNs).toISOString()} title={t('time.utc', { time: formatUtcDateTime(tsNs) })}>
      {ms ? formatLocalDateTimeMs(tsNs) : formatLocalDateTime(tsNs)}
      {showZone && ` ${zoneLabel()}`}
    </time>
  )
}
