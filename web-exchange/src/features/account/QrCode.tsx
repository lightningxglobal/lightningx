// 把 otpauth:// 地址在浏览器本地画成内联 SVG 二维码：不经任何外部服务、不写存储、不打印。
// 二维码库（qrcode-generator）只在这个组件挂上时才动态加载，不进主包。内容只在组件状态里，卸载即销毁。
// 底色与码点用固定的白与近黑（--on-accent、--on-warn 在两套主题里取值相同），四周留 4 格静区，深色主题下也能扫。
import { useEffect, useState } from 'react'

const QUIET = 4

export function QrCode({ text, label }: { text: string; label: string }) {
  const [shape, setShape] = useState<{ size: number; path: string } | null>(null)
  useEffect(() => {
    let alive = true
    void import('qrcode-generator').then(
      ({ default: qrcode }) => {
        if (!alive) return
        try {
          const qr = qrcode(0, 'M') // 0：按内容自动选版本
          qr.addData(text)
          qr.make()
          const n = qr.getModuleCount()
          let path = ''
          for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) if (qr.isDark(y, x)) path += `M${x + QUIET} ${y + QUIET}h1v1h-1z`
          setShape({ size: n + QUIET * 2, path })
        } catch {
          setShape(null) // 内容放不下：不画，种子文本仍在旁边
        }
      },
      () => { if (alive) setShape(null) },
    )
    return () => { alive = false }
  }, [text])
  if (shape === null) return null
  return (
    <svg className="acct-qr" role="img" aria-label={label} viewBox={`0 0 ${shape.size} ${shape.size}`} shapeRendering="crispEdges">
      <rect className="acct-qr-bg" width={shape.size} height={shape.size} />
      <path className="acct-qr-fg" d={shape.path} />
    </svg>
  )
}
