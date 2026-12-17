// 步骤 1 只有最小规则；令牌与「只许用语义变量」的守卫在步骤 2 加。
export default {
  extends: ['stylelint-config-html/vue'],
  rules: {
    'color-no-invalid-hex': true,
  },
}
