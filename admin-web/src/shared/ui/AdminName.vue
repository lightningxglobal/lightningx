<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

// 后端对「非本人」的操作员／开启人／引用号统一替换成哨兵 <other>（按调用者过滤）。
// 只做显示映射：不当操作员名用，不做链接或筛选，也不与 whoami 的 operator 比较（opened_by／by 来自 riskd 认证车道 principal，不一定等于操作员名）。
const OTHER = '<other>'
const props = defineProps<{ value: string }>()
const { t } = useI18n()
const other = computed(() => props.value === OTHER)
</script>

<template>
  <span
    v-if="other"
    class="other"
    role="note"
    data-other="true"
    :aria-label="t('visibility.otherAdmin')"
    :title="t('visibility.otherAdminHint')"
  >{{ t('visibility.otherAdmin') }}</span>
  <template v-else>
    {{ value }}
  </template>
</template>

<style scoped>
.other {
  color: var(--muted);
  font-style: italic;
}
</style>
