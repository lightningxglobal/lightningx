// 定点数：价量在后端是 int64；对外 JSON 里价量是按合约精度补零的十进制字符串（DEC1），
// 标识、序号、时间戳、计数是整数字符串。这里一律用 bigint 表示缩放整数。
// 绝不经过 number——超过 2^53 时 number 会静默丢精度。

const INT_RE = /^-?\d+$/
const INT64_MAX = (1n << 63n) - 1n
const INT64_MIN = -(1n << 63n)

/** 严格解析线上整数字符串。只接受 /^-?\d+$/ 且在 int64 范围内；"1.5" 之类直接抛错，绝不截断。 */
export function parseFixed(s: string): bigint {
  if (typeof s !== 'string' || !INT_RE.test(s)) {
    throw new Error(`不是合法的定点整数：${JSON.stringify(s)}`)
  }
  const v = BigInt(s)
  if (v > INT64_MAX || v < INT64_MIN) {
    throw new Error(`超出 int64 范围：${s}`)
  }
  return v
}

const WIRE_DECIMAL_RE = /^-?(0|[1-9]\d*)(\.\d+)?$/

/**
 * 严格解析线上的价量字符串（DEC1：按合约精度补零的十进制字符串，如 "65123.45000"）为缩放整数。
 * 小数位数就是这个值的精度，线上是定宽的，所以不需要目录就能还原：去掉小数点即是缩放整数。
 * 拒绝指数、前导加号、空白、多余前导零、裸小数点、超出 int64 的值——绝不经过 number。
 */
export function parseWireDecimal(s: string): bigint {
  if (typeof s !== 'string' || !WIRE_DECIMAL_RE.test(s)) {
    throw new Error(`不是合法的十进制价量字符串：${JSON.stringify(s)}`)
  }
  return parseFixed(s.replace('.', ''))
}

/** 把整数值按 scale 位小数显示，保留末尾的零（定宽，小数点才能对齐）。 */
export function formatFixed(v: bigint, scale: number): string {
  if (!Number.isInteger(scale) || scale < 0) {
    throw new Error(`scale 非法：${scale}`)
  }
  const neg = v < 0n
  const digits = (neg ? -v : v).toString().padStart(scale + 1, '0')
  const int = digits.slice(0, digits.length - scale)
  const frac = digits.slice(digits.length - scale)
  return `${neg ? '-' : ''}${int}${scale > 0 ? `.${frac}` : ''}`
}

export type DecimalError = 'EMPTY' | 'FORMAT' | 'TOO_MANY_DECIMALS' | 'TOO_LARGE'

export type DecimalResult = { ok: true; value: bigint } | { ok: false; error: DecimalError }

const DECIMAL_RE = /^(\d+)(?:\.(\d+))?$/

/** 把用户输入的小数（如 "65123.45"）按 scale 转成缩放整数。纯字符串运算，不经过 number。 */
export function parseDecimalInput(input: string, scale: number): DecimalResult {
  const s = input.trim()
  if (s === '') return { ok: false, error: 'EMPTY' }
  const m = DECIMAL_RE.exec(s)
  if (!m) return { ok: false, error: 'FORMAT' }
  const int = m[1] ?? ''
  const frac = m[2] ?? ''
  if (frac.length > scale) return { ok: false, error: 'TOO_MANY_DECIMALS' }
  const v = BigInt(int + frac.padEnd(scale, '0'))
  if (v > INT64_MAX) return { ok: false, error: 'TOO_LARGE' }
  return { ok: true, value: v }
}

/** 基点（万分之一）显示成百分比字符串，用于深度条宽度。 */
export function formatBasisPoints(bp: bigint): string {
  return `${formatFixed(bp, 2)}%`
}
