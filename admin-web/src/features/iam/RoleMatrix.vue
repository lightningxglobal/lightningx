<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { FEATURES, type FeatureId, type FeatureTier } from '../../api/generated/features.ts'
import { GRANTABLE_ROW_IDS, allowedTiers, featureLabelKey } from '../../api/iamRules.ts'

// 角色矩阵：每个功能项一行，三态控件（不可看／可看／可写）。每行是一个 radiogroup：
// Tab 进入当前档位，方向键（左右上下）在允许的档位间移动，Home／End 到头尾；不允许的档位禁用。
// 只写档位的非 none 项放进 modelValue（保持目录顺序，同一选择永远得到同一请求体）。
const props = defineProps<{ modelValue: { id: string; tier: FeatureTier }[]; disabled?: boolean }>()
const emit = defineEmits<{ 'update:modelValue': [v: { id: string; tier: FeatureTier }[]] }>()
const { t } = useI18n()
const TIERS: FeatureTier[] = ['none', 'read', 'write']
const root = ref<HTMLElement | null>(null)

const current = computed(() => new Map(props.modelValue.map((x) => [x.id, x.tier])))
const tierOf = (id: FeatureId): FeatureTier => current.value.get(id) ?? 'none'

function set(id: FeatureId, tier: FeatureTier): void {
  if (props.disabled || !allowedTiers(id).includes(tier)) return
  const next = new Map(current.value)
  if (tier === 'none') next.delete(id)
  else next.set(id, tier)
  emit(
    'update:modelValue',
    GRANTABLE_ROW_IDS.filter((x) => next.has(x)).map((x) => ({ id: x, tier: next.get(x) as FeatureTier })),
  )
}

async function onKey(e: KeyboardEvent, id: FeatureId): Promise<void> {
  const allowed = allowedTiers(id)
  const i = allowed.indexOf(tierOf(id))
  let to = -1
  if (e.key === 'ArrowRight' || e.key === 'ArrowDown') to = Math.min(allowed.length - 1, i + 1)
  else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') to = Math.max(0, i - 1)
  else if (e.key === 'Home') to = 0
  else if (e.key === 'End') to = allowed.length - 1
  if (to < 0) return
  e.preventDefault()
  const tier = allowed[to] as FeatureTier
  set(id, tier)
  await nextTick()
  root.value?.querySelector<HTMLElement>(`[data-testid="tier-${id}-${tier}"]`)?.focus()
}
const onlyNote = (id: FeatureId): string => {
  const d = FEATURES[id]
  return d.readOnly ? t('iam.roles.matrix.only.read') : d.writeOnly ? t('iam.roles.matrix.only.write') : ''
}
</script>

<template>
  <div
    ref="root"
    class="matrix"
    data-testid="role-matrix"
  >
    <p class="hint">
      {{ t('iam.roles.matrix.hint') }}
    </p>
    <div
      class="row head"
      aria-hidden="true"
    >
      <span>{{ t('iam.roles.matrix.feature') }}</span>
      <span
        v-for="x in TIERS"
        :key="x"
        class="c"
      >{{ t(`iam.tiers.${x}`) }}</span>
    </div>
    <div
      v-for="id in GRANTABLE_ROW_IDS"
      :key="id"
      class="row"
      role="radiogroup"
      :aria-label="t('iam.roles.matrix.rowLabel', { feature: t(featureLabelKey(id)) })"
      :data-testid="`matrix-row-${id}`"
    >
      <span class="f">
        {{ t(featureLabelKey(id)) }}
        <small class="id">{{ id }}</small>
        <small
          v-if="allowedTiers(id).length === 1"
          class="lock"
        >{{ t('iam.roles.matrix.locked') }}</small>
        <small
          v-else-if="onlyNote(id)"
          class="lock"
        >{{ onlyNote(id) }}</small>
      </span>
      <span
        v-for="x in TIERS"
        :key="x"
        class="c"
      >
        <button
          type="button"
          role="radio"
          class="radio"
          :class="{ on: tierOf(id) === x }"
          :aria-checked="tierOf(id) === x"
          :aria-label="`${t(featureLabelKey(id))}：${t(`iam.tiers.${x}`)}`"
          :tabindex="tierOf(id) === x ? 0 : -1"
          :disabled="disabled || !allowedTiers(id).includes(x)"
          :data-testid="`tier-${id}-${x}`"
          @click="set(id, x)"
          @keydown="onKey($event, id)"
        >
          {{ tierOf(id) === x ? '●' : '○' }}
        </button>
      </span>
    </div>
  </div>
</template>

<style scoped>
.hint {
  margin: 0 0 var(--sp-2);
  color: var(--muted);
  font-size: 13px;
}
.row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) repeat(3, 72px);
  align-items: center;
  gap: var(--sp-2);
  padding: 6px 8px;
  border-bottom: 1px solid var(--border);
  font-size: 13px;
}
.head {
  color: var(--text-2);
  font-weight: 600;
}
.c {
  text-align: center;
}
.f small {
  display: block;
  color: var(--muted);
  font-size: 12px;
}
.id {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
}
.radio {
  min-width: 36px;
  min-height: 32px;
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  background: var(--surface);
  color: var(--text);
  cursor: pointer;
}
.radio.on {
  border-color: var(--primary);
  color: var(--primary);
}
.radio:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
.radio:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
</style>
