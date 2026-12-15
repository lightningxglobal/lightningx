// 功能包样式表（src/features/**/*.css）的机器守卫（规划第 8 节「基座」）：
// 不写色值、不写死字号与间距——只能引用 shared/styles/tokens.css 的语义变量。
// 基座自己的样式（shared/、app/）是变量的定义处与基础件，不在守卫范围内，但也照同样的规矩写。
// 守卫真的会拦，见 src/test/featureGuards.test.ts；它接在 `npm run check` 里（lint:css）。

// 间距类属性的值：每一段只能是 var(--sp-…)、0、auto，或由它们组成的 calc()
const SPACING_VALUE = '/^((var\\(--sp-[a-z0-9]+\\)|0|auto|calc\\((var\\(--[a-z0-9-]+\\)|[-+*/ ()0-9.]|\\s)+\\))(\\s+|$))+$/'
const tokenOnly = (prefix) => [`/^var\\(--${prefix}-[a-z0-9]+\\)$/`, 'inherit']

export default {
  rules: {
    'color-no-hex': [true, { message: '功能包里不写色值：用语义变量，如 var(--up)、var(--text-2)、var(--bg-1)。' }],
    'color-named': ['never', { message: '功能包里不写颜色名：用语义变量。' }],
    'function-disallowed-list': [
      ['rgb', 'rgba', 'hsl', 'hsla', 'hwb', 'lab', 'lch', 'oklab', 'oklch', 'color'],
      { message: '功能包里不写色值函数：用语义变量（要淡色底用 --up-soft、--accent-soft 这一类）。' },
    ],
    // font 简写会把字号带进来：分开写 font-size / font-weight / font-family
    'property-disallowed-list': [['font'], { message: '功能包里不用 font 简写：分开写，并且字号用 var(--fs-…)。' }],
    'declaration-property-value-allowed-list': [
      {
        'font-size': tokenOnly('fs'),
        'line-height': tokenOnly('lh'),
        'font-weight': tokenOnly('fw'),
        '/^(margin|padding)(-(top|right|bottom|left|block|inline)(-(start|end))?)?$/': [SPACING_VALUE],
        '/^(gap|row-gap|column-gap)$/': [SPACING_VALUE],
        'border-radius': ['/^(var\\(--r-[a-z0-9]+\\)(\\s+|$))+$/', '0'],
      },
      { message: '功能包里不写死字号、行高、字重、间距、圆角：用刻度变量（--fs-*、--lh-*、--fw-*、--sp-*、--r-*）。' },
    ],
  },
}
