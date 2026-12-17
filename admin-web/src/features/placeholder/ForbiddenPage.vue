<script setup lang="ts">
import { computed } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { Button, Card, EmptyState } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { sanitizeNext } from '../../app/safeNext.ts'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const session = useSessionStore()

// from 只用于显示所需功能项／权限；不可信，须通过 sanitizeNext 并回查路由元信息。
const target = computed(() => {
  const from = sanitizeNext(route.query['from'], router)
  return from ? router.resolve(from).meta : null
})
const needFeatures = computed(() => [...(target.value?.navItem?.features ?? [])])
const need = computed(() => (needFeatures.value.length > 0 ? [] : [...(target.value?.permissions ?? [])]))
</script>

<template>
  <div data-testid="forbidden-page">
    <Card>
      <EmptyState
        :title="t('pages.forbidden')"
        :description="t('forbidden.body')"
      >
        <template #actions>
          <Button @click="router.push('/')">
            {{ t('forbidden.back') }}
          </Button>
        </template>
      </EmptyState>
      <p
        v-if="needFeatures.length > 0"
        class="line"
        data-testid="forbidden-features"
      >
        {{ t('forbidden.requiredFeatures', { features: needFeatures.join(', ') }) }}
      </p>
      <p
        v-if="need.length > 0"
        class="line"
        data-testid="forbidden-required"
      >
        {{ t('forbidden.required', { permissions: need.join(', ') }) }}
      </p>
      <p class="line">
        {{ t('forbidden.yours', { roles: session.whoami?.roles.join(', ') ?? '' }) }}
      </p>
    </Card>
  </div>
</template>

<style scoped>
.line {
  margin: var(--sp-2) 0 0;
  text-align: center;
  color: var(--text-2);
}
</style>
