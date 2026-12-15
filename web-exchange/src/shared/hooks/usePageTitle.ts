import { useEffect } from 'react'
import { pageTitle } from '../brand'

/** 设置浏览器标签标题：`细节 · 站名`。 */
export function usePageTitle(detail?: string): void {
  useEffect(() => {
    document.title = pageTitle(detail)
  }, [detail])
}
