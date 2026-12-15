// 浏览器端生成 CSV 并触发下载。只导出调用方给的行（当前已载入的一页）；数字列用定宽十进制原文，不经过 number。
// 文本列（合约、客户端委托号这类用户可控的字符串）以 = + - @ 开头时前面补一个单引号，防止表格软件当公式执行。

const BOM = String.fromCharCode(0xfeff)
// 先跳过开头的空白再判断：' =1+1' 在表格软件里同样会被当公式；开头是制表符、回车的也要防
const FORMULA_START = /^[\t\r ]*[=+\-@]|^[\t\r]/

function cell(value: string, text: boolean): string {
  const safe = text && FORMULA_START.test(value) ? `'${value}` : value
  return /[",\r\n]/.test(safe) ? `"${safe.replaceAll('"', '""')}"` : safe
}

export interface CsvColumn<R> {
  header: string
  value: (row: R) => string
  /** 文本列：做公式防护。数字列（定宽十进制）不做——负数的 - 开头是合法的。 */
  text?: boolean
}

export function toCsv<R>(columns: readonly CsvColumn<R>[], rows: readonly R[]): string {
  const head = columns.map((c) => cell(c.header, true)).join(',')
  const body = rows.map((r) => columns.map((c) => cell(c.value(r), c.text === true)).join(','))
  return `${[head, ...body].join('\r\n')}\r\n`
}

/** 触发浏览器下载。带 BOM，Excel 打开不会乱码。 */
export function downloadCsv(filename: string, csv: string): void {
  const url = URL.createObjectURL(new Blob([BOM, csv], { type: 'text/csv;charset=utf-8' }))
  const a = document.createElement('a')
  a.href = url
  a.download = filename
  document.body.append(a)
  a.click()
  a.remove()
  URL.revokeObjectURL(url)
}
