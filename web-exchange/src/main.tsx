import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './app/App'
import { initI18n } from './shared/i18n'
import { applyTheme } from './shared/theme/theme'
import './shared/styles/tokens.css'
import './shared/styles/base.css'
import './shared/ui/ui.css'
import './app/app.css'

const root = document.getElementById('root')
if (!root) throw new Error('missing #root')
applyTheme() // 首次渲染前定好主题，不闪
// 当前语言的语言包到手后再渲染：界面不会先出现文案键
void initI18n().then(() => {
  createRoot(root).render(
    <StrictMode>
      <App />
    </StrictMode>,
  )
})
