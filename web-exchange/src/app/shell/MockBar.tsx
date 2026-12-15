import { useTranslation } from 'react-i18next'
import { Icon, Tag, Tooltip } from '../../shared/ui'
import { useMockBadges } from './mockRegistry'

/** 顶栏下面常驻的一条细窄「模拟数据」条：有哪个包开了模拟层就显示哪个；没有就不占位置。只在开发服务器里会有登记。 */
export function MockBar() {
  useTranslation() // 语言切换时重新取词
  const entries = useMockBadges()
  if (entries.length === 0) return null
  return (
    <div className="app-mockbar" data-testid="mock-bar">
      {entries.map((e) => (
        <span key={e.id} className="app-mockbar-item">
          <Tag tone="warn">{e.title()}</Tag>
          <Tooltip content={e.info()}><button type="button" className="app-mockbar-info" aria-label={e.title()}><Icon name="info" /></button></Tooltip>
          {e.Extra !== undefined && <e.Extra />}
        </span>
      ))}
    </div>
  )
}
