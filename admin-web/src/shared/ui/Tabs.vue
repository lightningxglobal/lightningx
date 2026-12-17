<script setup lang="ts">
defineOptions({ name: 'UiTabs' })

import { ref, useId } from 'vue'

export interface TabItem {
  id: string
  label: string
  // 页签上的数字徽标（例如这一页的问题数）；缺省或 0 不显示。badgeLabel 是读屏文字（徽标本身对读屏隐藏，文字挂在页签名后面）。
  badge?: number
  badgeLabel?: string
}

// keepPanels：每个页签一个面板（插槽 panel-<id>），切换只隐藏不卸载，其他页上输入过的值都保留；缺省是单个面板、插槽 default。
const props = defineProps<{ items: TabItem[]; label?: string; keepPanels?: boolean }>()
const model = defineModel<string>({ required: true })
const uid = useId()
const tabEls = ref<HTMLElement[]>([])

function select(i: number) {
  const item = props.items[i]
  if (!item) return
  model.value = item.id
  tabEls.value[i]?.focus()
}

function onKeydown(e: KeyboardEvent, i: number) {
  const n = props.items.length
  let next = -1
  if (e.key === 'ArrowRight') next = (i + 1) % n
  else if (e.key === 'ArrowLeft') next = (i - 1 + n) % n
  else if (e.key === 'Home') next = 0
  else if (e.key === 'End') next = n - 1
  if (next >= 0) {
    e.preventDefault()
    select(next)
  }
}
</script>

<template>
  <div class="tabs">
    <div
      role="tablist"
      class="list"
      :aria-label="label"
    >
      <button
        v-for="(t, i) in items"
        :id="`${uid}-tab-${t.id}`"
        :key="t.id"
        :ref="(el) => { if (el) tabEls[i] = el as HTMLElement }"
        type="button"
        role="tab"
        class="tab"
        :aria-selected="model === t.id"
        :aria-controls="keepPanels ? `${uid}-panel-${t.id}` : `${uid}-panel`"
        :tabindex="model === t.id ? 0 : -1"
        @click="select(i)"
        @keydown="onKeydown($event, i)"
      >
        {{ t.label }}
        <template v-if="t.badge">
          <span
            class="badge"
            aria-hidden="true"
            :data-testid="`tab-badge-${t.id}`"
          >{{ t.badge }}</span>
          <span class="sr">{{ t.badgeLabel ?? '' }}</span>
        </template>
      </button>
    </div>
    <template v-if="keepPanels">
      <div
        v-for="t in items"
        v-show="model === t.id"
        :id="`${uid}-panel-${t.id}`"
        :key="t.id"
        role="tabpanel"
        class="panel"
        :aria-labelledby="`${uid}-tab-${t.id}`"
        tabindex="0"
        :data-testid="`tab-panel-${t.id}`"
      >
        <slot :name="`panel-${t.id}`" />
      </div>
    </template>
    <div
      v-else
      :id="`${uid}-panel`"
      role="tabpanel"
      class="panel"
      :aria-labelledby="`${uid}-tab-${model}`"
      tabindex="0"
    >
      <slot :active="model" />
    </div>
  </div>
</template>

<style scoped>
.list {
  display: flex;
  gap: 4px;
  border-bottom: 1px solid var(--border);
}
.tab {
  font: inherit;
  padding: 8px 16px;
  background: transparent;
  color: var(--text-2);
  border: 0;
  border-bottom: 2px solid transparent;
  cursor: pointer;
}
.tab[aria-selected='true'] {
  color: var(--text);
  font-weight: 600;
  border-bottom-color: var(--primary);
}
.badge {
  display: inline-block;
  min-width: 18px;
  margin-left: 6px;
  padding: 0 5px;
  font-size: 12px;
  line-height: 18px;
  text-align: center;
  color: var(--bad);
  background: var(--bad-bg);
  border: 1px solid var(--bad);
  border-radius: 9px;
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.tab {
  position: relative;
}
.tab:focus-visible,
.panel:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.panel {
  padding-top: 16px;
}
</style>
