// 时长（毫秒）解析：只认纯十进制数字串。不用一元 + 或 Number(…)（会把 '0x10'、'1e3' 当成数）。
// 本文件是 guard.test.ts 里「禁止一元 + 与 Number(」的唯一豁免。
export function parseDurationMs(raw: string | undefined | null): number | null {
  if (raw === undefined || raw === null || !/^\d+$/.test(raw)) return null
  const n = Number.parseInt(raw, 10)
  return Number.isSafeInteger(n) ? n : null
}
