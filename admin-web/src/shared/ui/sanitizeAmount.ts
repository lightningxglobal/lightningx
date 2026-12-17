// 金额／数量／价格一律是字符串：只留十进制数字与第一个小数点，绝不转成 JS 数值。
export function sanitizeAmount(raw: string): string {
  let out = ''
  let dot = false
  for (const ch of raw) {
    if (ch >= '0' && ch <= '9') out += ch
    else if (ch === '.' && !dot) {
      dot = true
      out += ch
    }
  }
  return out
}
