import js from '@eslint/js'
import tseslint from 'typescript-eslint'
import globals from 'globals'

// 价量是 int64 的 BigInt。Number()/parseInt/parseFloat 会在 2^53 以上静默丢精度，
// 而且不报错——所以由机器守，不靠人记得。
// 例外只有两处，见下面的豁免块。
const numericMessage =
  '价量禁止用 Number/parseInt/parseFloat（超过 2^53 静默丢精度）。解析用 parseFixed，显示用 formatFixed。'

export const noLossyNumber = [
  'error',
  { selector: "CallExpression[callee.name=/^(Number|parseInt|parseFloat)$/]", message: numericMessage },
  {
    selector:
      "CallExpression[callee.type='MemberExpression'][callee.object.name='Number'][callee.property.name=/^(parseInt|parseFloat)$/]",
    message: numericMessage,
  },
  { selector: "NewExpression[callee.name='Number']", message: numericMessage },
  { selector: "UnaryExpression[operator='+']", message: '一元 + 是 Number() 的另一种写法，价量禁用。' },
]

// ---- 功能包（src/features/）的机器守卫（规划第 8 节「基座」）----
// 四个功能包并行写页面，观感要像一个网站：颜色、字号、间距只能来自语义变量（shared/styles/tokens.css），
// 界面文字只能来自文案键（多语言），行为组件只能用基座封好的那一套（shared/ui）。
// 样式表里的色值、字号、间距字面量由 stylelint 守（stylelint.config.js）；这里守 TS/TSX。
// 守卫真的会拦，见 src/test/featureGuards.test.ts。
const COLOR = '/#[0-9a-fA-F]{3,8}\\b|\\b(rgb|rgba|hsl|hsla|hwb|oklch|oklab)\\(/'
const CJK = '/[\\u3400-\\u9fff\\uff00-\\uffef\\u3000-\\u303f]/'
const colorMessage = '功能包里不写色值：用语义变量（var(--up)、var(--text-2)…），JS 里要色值用 shared/theme 的 cssVar()。'
const styleMessage = '功能包里不写内联样式的字面量（字号、间距、色值）：写在本包的 .css 里并用语义变量；style 只放运行时算出来的值（如深度条宽度）。'
const storageMessage = '功能包不直接碰 localStorage / sessionStorage：偏好只经 shared/prefs（键是白名单），凭据不许进任何浏览器存储。'
const textMessage = '功能包的组件里不写死面向用户的文字：放进本包的 locales/<语言>.ts，用 t(\'键\') 取（两种语言都要有）。'

export const featureSyntax = [
  { selector: `Literal[value=${COLOR}]`, message: colorMessage },
  { selector: `TemplateElement[value.raw=${COLOR}]`, message: colorMessage },
  { selector: "JSXAttribute[name.name='style'] Literal", message: styleMessage },
  { selector: "JSXAttribute[name.name='style'] TemplateLiteral", message: styleMessage },
  // 标签之间的文字：凡是含字母（任何文字系统）的都算；纯符号与数字（·、—、/）不算
  { selector: 'JSXText[value=/\\p{L}/u]', message: textMessage },
  { selector: 'JSXElement > JSXExpressionContainer > Literal[value=/\\p{L}/u]', message: textMessage },
  { selector: 'JSXElement > JSXExpressionContainer > TemplateLiteral > TemplateElement[value.raw=/\\p{L}/u]', message: textMessage },
  // 花括号里的三元与 && / ||：{ok ? 'Buy' : 'Sell'}、{open && 'Close'}（只看这一层，不追更深的嵌套）
  { selector: 'JSXElement > JSXExpressionContainer > ConditionalExpression > Literal[value=/\\p{L}/u]', message: textMessage },
  { selector: 'JSXElement > JSXExpressionContainer > LogicalExpression > Literal[value=/\\p{L}/u]', message: textMessage },
  // 三元里的模板字符串（标签之间或属性里都算）：{ok ? `Buy ${n}` : null}
  { selector: 'JSXExpressionContainer > ConditionalExpression > TemplateLiteral > TemplateElement[value.raw=/\\p{L}/u]', message: textMessage },
  // 文字类属性里的三元与 && / ||：title={ok ? 'Buy' : 'Sell'}
  { selector: "JSXAttribute[name.name=/^(aria-label|title|alt|placeholder|label)$/] > JSXExpressionContainer > ConditionalExpression > Literal[value=/\\p{L}/u]", message: textMessage },
  { selector: "JSXAttribute[name.name=/^(aria-label|title|alt|placeholder|label)$/] > JSXExpressionContainer > LogicalExpression > Literal[value=/\\p{L}/u]", message: textMessage },
  { selector: "JSXAttribute[name.name=/^(aria-label|title|alt|placeholder|label)$/] > Literal[value=/\\p{L}/u]", message: textMessage },
  { selector: "JSXAttribute[name.name=/^(aria-label|title|alt|placeholder|label)$/] > JSXExpressionContainer > Literal[value=/\\p{L}/u]", message: textMessage },
  // 中日韩文字的字面量出现在功能包的任何代码里都是写死的文案（校验信息、提示语、抛给界面的错误）
  { selector: `Literal[value=${CJK}]`, message: textMessage },
  { selector: `TemplateElement[value.raw=${CJK}]`, message: textMessage },
  // 浏览器存储只经 shared/prefs（白名单）；window.localStorage、globalThis.sessionStorage 这类写法在这里拦，裸写的由 no-restricted-globals 拦
  { selector: 'MemberExpression[property.name=/^(localStorage|sessionStorage)$/]', message: storageMessage },
]

export const FEATURE_PACKAGES = ['market', 'trade', 'assets', 'account', 'home']
const radixPattern = { group: ['radix-ui', 'radix-ui/*', '@radix-ui/*'], message: '功能包不直接引用底层行为组件库：用 shared/ui 的基础件；缺哪个告诉协调人，由基座补。' }

/** 某个功能包的引用限制：不引底层行为库，也不引别的功能包（两包都要用的东西放 api/ 或 shared/，经协调人）。 */
export const featureImports = (pkg) => [
  'error',
  {
    patterns: [
      radixPattern,
      {
        group: FEATURE_PACKAGES.filter((p) => p !== pkg).flatMap((p) => [`**/features/${p}`, `**/features/${p}/**`, `../${p}`, `../${p}/**`, `../../${p}/**`, `../../../${p}/**`, `../../../../${p}/**`]),
        message: '功能包之间不互相引用：两个包都要用的类型与函数放 api/ 或 shared/（告诉协调人），交易页里两包只经 useTradePage() 传递。',
      },
    ],
  },
]

export const featureGlobals = ['error', { name: 'localStorage', message: storageMessage }, { name: 'sessionStorage', message: storageMessage }]

export default tseslint.config(
  { ignores: ['dist', 'src/gen', 'node_modules', 'test-results', 'playwright-report', '.e2e-bin'] },
  js.configs.recommended,
  ...tseslint.configs.recommended,
  {
    files: ['**/*.{ts,tsx}'],
    languageOptions: { globals: { ...globals.browser, ...globals.node } },
    rules: { 'no-restricted-syntax': noLossyNumber },
  },
  {
    // 功能包：在全站规则之上加守卫。语言包本身就是放文字的地方，测试里的断言文字也不算界面文字。
    files: ['src/features/**/*.{ts,tsx}'],
    ignores: ['src/features/*/locales/**', 'src/features/**/*.test.{ts,tsx}'],
    rules: { 'no-restricted-syntax': [...noLossyNumber, ...featureSyntax], 'no-restricted-globals': featureGlobals },
  },
  ...FEATURE_PACKAGES.map((pkg) => ({
    files: [`src/features/${pkg}/**/*.{ts,tsx}`],
    ignores: ['src/features/**/*.test.{ts,tsx}'],
    rules: { 'no-restricted-imports': featureImports(pkg) },
  })),
  {
    // 两处豁免：K 线图的显示边界（数字只进图表、不回流），以及时间的显示（纪元毫秒不是价量，Date 只收 number）。
    // 豁免的只是「禁止 Number()」这一组；chartValue.ts 在功能包里，功能包的守卫照旧。
    files: ['src/shared/format/time.ts', 'src/shared/format/chartNumber.ts'],
    rules: { 'no-restricted-syntax': 'off' },
  },
  {
    files: ['src/features/market/chartValue.ts'],
    rules: { 'no-restricted-syntax': ['error', ...featureSyntax] },
  },
)
