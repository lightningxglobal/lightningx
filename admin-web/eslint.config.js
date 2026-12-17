import js from '@eslint/js'
import tseslint from 'typescript-eslint'
import vue from 'eslint-plugin-vue'
import globals from 'globals'

export default tseslint.config(
  { ignores: ['dist', 'dist-e2e', 'coverage', 'node_modules', 'test-results', 'playwright-report', 'prototype/**'] },
  js.configs.recommended,
  ...tseslint.configs.recommended,
  ...vue.configs['flat/recommended'],
  {
    files: ['**/*.{ts,vue,mjs}'],
    languageOptions: {
      globals: { ...globals.browser, ...globals.node },
      parserOptions: { parser: tseslint.parser },
    },
  },
  {
    // mock 只能由入口按构建开关动态引入（src/main.ts）和测试使用，其余源码一律不得引用。
    files: ['src/**/*.{ts,vue}'],
    ignores: ['src/main.ts', 'src/**/*.test.ts', 'src/test-utils.ts', 'src/api/mock/**'],
    rules: {
      'no-restricted-imports': [
        'error',
        { patterns: [{ group: ['**/api/mock/**', '**/mock/index.ts', '**/mock/index'], message: 'mock 只能由 src/main.ts 与测试引用' }] },
      ],
      // import() 动态引入不在 no-restricted-imports 的覆盖内，单独禁。
      'no-restricted-syntax': ['error', { selector: 'ImportExpression[source.value=/api\\/mock/]', message: 'mock 只能由 src/main.ts 与测试引用' }],
    },
  },
)
