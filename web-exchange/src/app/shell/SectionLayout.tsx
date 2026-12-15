import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { NavLink, Outlet } from 'react-router'
import { ACCOUNT_WORKSPACE } from '../nav'

export function SectionLayout({ children }: { children?: ReactNode }) {
  const { t } = useTranslation()
  return (
    <div className="app-section app-section-side">
      <nav className="app-subnav" aria-label={t('nav.sections')}>
        {ACCOUNT_WORKSPACE.map((group) => (
          <div className="app-subnav-group" key={group.label} role="group" aria-label={t(group.label)}>
            <span className="app-subnav-label">{t(group.label)}</span>
            {group.items.map((item) => (
              <NavLink key={item.key} end to={item.to} className={({ isActive }) => (isActive ? 'app-subnav-link on' : 'app-subnav-link')}>
                {t(item.label)}
              </NavLink>
            ))}
          </div>
        ))}
      </nav>
      {children ?? <Outlet />}
    </div>
  )
}
