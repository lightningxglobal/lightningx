<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import AppIcon from '../shared/icons/AppIcon.vue'
import { IconButton } from '../shared/ui/index.ts'
import { useTheme } from '../shared/theme/theme.ts'

// 浅色↔深色一键切换。图标表示「点击后会变成什么」之外的当前态会有歧义，所以：图标显示当前态
// （浅色＝太阳、深色＝月亮），可访问名称写明当前态与动作。
const { t } = useI18n()
const { effective, toggleTheme } = useTheme()
const label = computed(() => t('top.themeToggle', { theme: t(effective.value === 'dark' ? 'top.themeDark' : 'top.themeLight') }))
</script>

<template>
  <IconButton
    :label="label"
    class="theme-toggle"
    data-testid="theme-toggle"
    @click="toggleTheme"
  >
    <AppIcon :name="effective === 'dark' ? 'moon' : 'sun'" />
  </IconButton>
</template>

<style scoped>
.theme-toggle {
  border-color: var(--border-strong);
}
</style>
