// 十进制字符串的专用小工具：序号、编号这类 u64 大数不经 Number（会在 2^53 以上失真）。
// 只接受规范写法（非负整数、无前导零、无符号、无空白），其余一律当「读不到」返回 null，由调用方显示「—」。

const CANON = /^(0|[1-9][0-9]*)$/

export function isDecimal(s: unknown): s is string {
  return typeof s === 'string' && CANON.test(s)
}

function cmp(a: string, b: string): number {
  if (a.length !== b.length) return a.length < b.length ? -1 : 1
  return a === b ? 0 : a < b ? -1 : 1
}

// a - b。任一不是规范十进制，或 a < b（结果为负，不编造）时返回 null。
export function subDecimal(a: unknown, b: unknown): string | null {
  if (!isDecimal(a) || !isDecimal(b) || cmp(a, b) < 0) return null
  const out: number[] = []
  let borrow = 0
  for (let i = 0; i < a.length; i++) {
    const da = a.charCodeAt(a.length - 1 - i) - 48
    const db = i < b.length ? b.charCodeAt(b.length - 1 - i) - 48 : 0
    let d = da - db - borrow
    borrow = d < 0 ? 1 : 0
    if (d < 0) d += 10
    out.push(d)
  }
  while (out.length > 1 && out[out.length - 1] === 0) out.pop()
  return out.reverse().join('')
}

// 进度条填充比例（已应用 / 日志末尾），返回两位小数的百分数字符串如 "99.87"；落后时上限 99.99，
// 不会把「还在落后」画成满格。读不到、已应用超过日志末尾、末尾为 0 且已应用不为 0 都返回 null。
export function fillPercent(applied: unknown, end: unknown): string | null {
  const lag = subDecimal(end, applied)
  if (lag === null || !isDecimal(applied)) return null
  if (lag === '0') return '100'
  const bp = (BigInt(applied) * 10000n) / BigInt(end as string)
  const capped = bp > 9999n ? 9999n : bp
  return `${capped / 100n}.${String(capped % 100n).padStart(2, '0')}`
}

// ---- 小数十进制（价量、成交额）----
// 价量一律是字符串，不经 Number／parseFloat；加法与比较用 BigInt 对齐小数位后精确计算。
// 只认规范写法：可选负号、无前导零的整数部分、可选小数部分（至少一位）。其余一律当「读不到」返回 null。

const DEC = /^(-?)(0|[1-9][0-9]*)(?:\.([0-9]+))?$/

interface Parsed {
  neg: boolean
  int: string
  frac: string
}

function parseDec(s: unknown): Parsed | null {
  if (typeof s !== 'string') return null
  const m = DEC.exec(s)
  if (!m) return null
  return { neg: m[1] === '-', int: m[2] as string, frac: m[3] ?? '' }
}

export function isDecimalString(s: unknown): s is string {
  return parseDec(s) !== null
}

function scaled(p: Parsed, scale: number): bigint {
  const v = BigInt(p.int + p.frac.padEnd(scale, '0'))
  return p.neg ? -v : v
}

// a + b，仅限非负十进制。小数位取两者较大者（保留末尾的 0）；任一读不到或为负时返回 null。
export function addDecimal(a: unknown, b: unknown): string | null {
  const pa = parseDec(a)
  const pb = parseDec(b)
  if (!pa || !pb || pa.neg || pb.neg) return null
  const scale = Math.max(pa.frac.length, pb.frac.length)
  const sum = (scaled(pa, scale) + scaled(pb, scale)).toString().padStart(scale + 1, '0')
  return scale === 0 ? sum : `${sum.slice(0, sum.length - scale)}.${sum.slice(sum.length - scale)}`
}

// 带符号比较；小数位不等也按数值比（"1.5" 与 "1.50" 相等）。任一读不到返回 null。
export function compareDecimal(a: unknown, b: unknown): -1 | 0 | 1 | null {
  const pa = parseDec(a)
  const pb = parseDec(b)
  if (!pa || !pb) return null
  const scale = Math.max(pa.frac.length, pb.frac.length)
  const x = scaled(pa, scale)
  const y = scaled(pb, scale)
  return x < y ? -1 : x > y ? 1 : 0
}

// 符号：负、零、正；读不到返回 null。「-0.000000」是零。
export function signOf(s: unknown): -1 | 0 | 1 | null {
  return compareDecimal(s, '0')
}

// 整数部分按三位分组（分隔符固定为逗号，中英文界面一致）；读不到返回 null。
export function groupDigits(s: unknown): string | null {
  const p = parseDec(s)
  if (!p) return null
  const grouped = p.int.replace(/\B(?=([0-9]{3})+$)/g, ',')
  return `${p.neg ? '-' : ''}${grouped}${p.frac ? `.${p.frac}` : ''}`
}

// 把小数位数调到合约配置的精度：位数不足补 0；位数多出来时，多出的全是 0 就去掉，否则原样保留
//（不四舍五入，宁可多显示几位也不改数）。读不到返回 null。
export function fitScale(s: unknown, scale: number): string | null {
  const p = parseDec(s)
  if (!p) return null
  let frac = p.frac
  if (frac.length < scale) frac = frac.padEnd(scale, '0')
  else if (frac.length > scale) {
    const extra = frac.slice(scale)
    if (/^0*$/.test(extra)) frac = frac.slice(0, scale)
  }
  return `${p.neg ? '-' : ''}${p.int}${frac ? `.${frac}` : ''}`
}

// 展示用：按精度对齐再分组。scale 为 null（没有合约表）时按原字符串分组。读不到返回 null。
export function formatDecimal(s: unknown, scale: number | null): string | null {
  const fitted = scale === null ? (isDecimalString(s) ? s : null) : fitScale(s, scale)
  return fitted === null ? null : groupDigits(fitted)
}

// 去掉小数末尾多余的 0，但至少留 minFrac 位（无损）；读不到返回 null。
export function trimFrac(s: unknown, minFrac: number): string | null {
  const p = parseDec(s)
  if (!p) return null
  let frac = p.frac
  while (frac.length > minFrac && frac.endsWith('0')) frac = frac.slice(0, -1)
  frac = frac.padEnd(minFrac, '0')
  return `${p.neg ? '-' : ''}${p.int}${frac ? `.${frac}` : ''}`
}
