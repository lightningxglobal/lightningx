// 基座的接口汇总：请求内核、会话恢复，以及现有界面用到的全部端点。
// 现有代码与测试经这里引用（`import * as api from '../api'`）；功能包新增的调用写在自己的领域文件里并直接引用那个文件，不改这里。
export * from './auth'
export * from './client'
export * from './depth'
export * from './instruments'
export * from './market'
export * from './orders'
export * from './trading'
