<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { Button, Input, Select } from '../../shared/ui/index.ts'
import { parseDurationMs } from '../../shared/refresh/parseDuration.ts'
import { PAGE_SIZES, type Paged } from './marketModel.ts'

const props = defineProps<{ paged: Paged<unknown>; size: number }>()
const emit = defineEmits<{ page: [page: number]; size: [size: number] }>()
const { t } = useI18n()

const sizeOptions = PAGE_SIZES.map((n) => ({ value: String(n), label: String(n) }))
const jump = ref('')

function onSize(v: string) {
  const n = parseDurationMs(v)
  if (n !== null) emit('size', n)
}
function onJump() {
  const n = parseDurationMs(jump.value.trim())
  if (n === null || n < 1) return
  emit('page', n) // 越界由页面回到最后一页
  jump.value = ''
}
</script>

<template>
  <nav
    class="pager"
    :aria-label="t('market.pager.label')"
    data-testid="pager"
  >
    <span
      class="total"
      data-testid="pager-total"
      aria-live="polite"
    >{{
      paged.total === 0 ? t('market.pager.none') : t('market.pager.total', { total: paged.total, from: paged.from, to: paged.to })
    }}</span>
    <Select
      :model-value="String(size)"
      :label="t('market.pager.size')"
      :options="sizeOptions"
      data-testid="pager-size"
      @update:model-value="onSize"
    />
    <div class="nav">
      <Button
        :disabled="props.paged.page <= 1"
        data-testid="pager-prev"
        @click="emit('page', props.paged.page - 1)"
      >
        {{ t('market.pager.prev') }}
      </Button>
      <span
        class="cur"
        data-testid="pager-page"
      >{{ t('market.pager.page', { page: paged.page, pages: paged.pages }) }}</span>
      <Button
        :disabled="props.paged.page >= props.paged.pages"
        data-testid="pager-next"
        @click="emit('page', props.paged.page + 1)"
      >
        {{ t('market.pager.next') }}
      </Button>
    </div>
    <form
      class="jump"
      @submit.prevent="onJump"
    >
      <Input
        v-model="jump"
        :label="t('market.pager.jumpLabel')"
        data-testid="pager-jump"
        autocomplete="off"
      />
      <Button
        type="submit"
        data-testid="pager-jump-go"
      >
        {{ t('market.pager.jump') }}
      </Button>
    </form>
  </nav>
</template>

<style scoped>
.pager {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--sp-4);
  padding: var(--sp-3) var(--sp-4);
  border-top: 1px solid var(--border);
  font-size: var(--fs-table);
}
.total {
  margin-right: auto;
  color: var(--text-2);
  align-self: center;
}
.nav,
.jump {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-2);
}
.jump :deep(.ctl) {
  width: 72px;
}
.cur {
  align-self: center;
  font-variant-numeric: tabular-nums;
  color: var(--text-2);
}
</style>
