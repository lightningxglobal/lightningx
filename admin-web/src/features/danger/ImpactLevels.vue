<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { ActionId, Impact } from './actions.ts'

// 影响说明按级别分写。收紧类（暂停／只许平仓）用三级列表高亮「本次」；放松与受理开关写一段话。
defineProps<{ impact: Impact; actionId: ActionId; textKey?: string; params?: Record<string, unknown> }>()
const { t } = useI18n()
const LEVELS = ['close_only', 'instrument', 'platform'] as const
</script>

<template>
  <div data-testid="danger-impact">
    <div class="lab">
      {{ t('danger.impact.title') }}
    </div>
    <ol
      v-if="impact.kind === 'tiers'"
      class="tiers"
    >
      <li
        v-for="(lv, i) in LEVELS"
        :key="lv"
        class="tier"
        :class="{ cur: impact.current === lv }"
        :data-level="lv"
        :data-current="impact.current === lv ? 'true' : 'false'"
      >
        <span
          class="lv"
          aria-hidden="true"
        >{{ i + 1 }}</span>
        <span>
          <b>{{ t(`danger.impact.tiers.${lv}.title`) }}</b>
          {{ t(`danger.impact.tiers.${lv}.body`) }}
        </span>
        <span class="tag">{{ impact.current === lv ? '▲ ' + t('danger.impact.current') : t('danger.impact.notCurrent') }}</span>
      </li>
    </ol>
    <p
      v-else
      class="text"
    >
      {{ t(textKey ?? `danger.impact.text.${actionId}`, params ?? {}) }}
    </p>
  </div>
</template>

<style scoped>
.lab {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
  margin-bottom: 6px;
}
.tiers {
  display: grid;
  gap: 6px;
  margin: 0;
  padding: 0;
  list-style: none;
}
.tier {
  display: grid;
  grid-template-columns: 30px 1fr auto;
  gap: 12px;
  align-items: center;
  padding: 6px 14px;
  border-radius: 12px;
  border: 1px solid var(--border);
  font-size: 13px;
  line-height: 20px;
  color: var(--text-2);
}
.tier b {
  display: block;
  color: var(--text);
  font-size: 14px;
}
.lv {
  width: 30px;
  height: 30px;
  border-radius: 10px;
  background: var(--surface-2);
  display: grid;
  place-items: center;
  font-weight: 600;
}
.tag {
  font-size: 12px;
  white-space: nowrap;
}
.tier.cur {
  border: 2px solid var(--danger);
  background: var(--bad-bg);
  padding: 5px 13px;
  color: var(--bad);
}
.tier.cur b {
  color: var(--bad);
}
.tier.cur .lv {
  background: var(--danger);
  color: var(--on-danger);
}
.text {
  margin: 0;
  padding: 10px 14px;
  border-radius: 12px;
  background: var(--surface-2);
  font-size: 14px;
  line-height: 22px;
}
</style>
