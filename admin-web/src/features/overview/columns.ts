import type { PendingIntent } from '../../api/types.ts'

// 待办意图表的列，只此一份（页面与 i18n 校验共用）；Record 约束保证与 PendingIntent 字段一一对应。
export const COLUMN_KEYS = Object.keys({
  intent_id: 0,
  group: 0,
  kind: 0,
  resource: 0,
  operator: 0,
  ref: 0,
  state: 0,
  attempts: 0,
  last_error: 0,
  next_attempt_at: 0,
  created_at: 0,
  late: 0,
} satisfies Record<keyof PendingIntent, 0>) as (keyof PendingIntent)[]
