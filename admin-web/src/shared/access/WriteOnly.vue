<script setup lang="ts">
import { computed } from 'vue'
import { useFeatureTier } from './useFeatureTier.ts'
import ReadOnlyNotice from './ReadOnlyNotice.vue'

defineOptions({ name: 'WriteOnly' })

// 包住写按钮／写表单：
// - write 档：正常渲染插槽；
// - read 档：mode=hide（默认）不渲染插槽；mode=disable 渲染但整体禁用（fieldset disabled）；都显示「只读」提示条（notice=false 可关）；
// - none 档：功能已隐藏，什么都不渲染。
// 只做显隐；权威在后端。
// 注意（mode=disable）：fieldset 的 disabled 只禁用表单控件，不禁用 <a> 链接，写入口别做成链接；
// 同一页有多个 WriteOnly 时每个 read 档实例都会各出一条提示条，除第一个外请传 notice=false。
const props = withDefaults(defineProps<{ feature: string; mode?: 'hide' | 'disable'; notice?: boolean }>(), { mode: 'hide', notice: true })
const { tier } = useFeatureTier(() => props.feature)
const showNotice = computed(() => tier.value === 'read' && props.notice)
</script>

<template>
  <slot v-if="tier === 'write'" />
  <template v-else-if="tier === 'read'">
    <ReadOnlyNotice v-if="showNotice" />
    <fieldset
      v-if="mode === 'disable'"
      disabled
      class="ro"
      data-testid="write-disabled"
    >
      <slot />
    </fieldset>
  </template>
</template>

<style scoped>
.ro {
  margin: 0;
  padding: 0;
  border: 0;
  min-width: 0;
  opacity: 0.6;
}
</style>
