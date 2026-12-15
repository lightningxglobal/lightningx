// 文案键的类型：以繁体中文语言包为准。引用不存在的键（t('nav.nope')）编译不过。
import type common from './locales/zh-Hant/common'
import type errors from './locales/zh-Hant/errors'
import type account from '../../features/account/locales/zh-Hant'
import type assets from '../../features/assets/locales/zh-Hant'
import type home from '../../features/home/locales/zh-Hant'
import type market from '../../features/market/locales/zh-Hant'
import type trade from '../../features/trade/locales/zh-Hant'

declare module 'i18next' {
  interface CustomTypeOptions {
    defaultNS: 'common'
    returnNull: false
    resources: {
      common: typeof common
      errors: typeof errors
      market: typeof market
      trade: typeof trade
      assets: typeof assets
      account: typeof account
      home: typeof home
    }
  }
}
