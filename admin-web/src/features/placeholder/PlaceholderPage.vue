<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { accessOf } from '../../app/nav.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import TierBadge from '../../shared/access/TierBadge.vue'
import WriteOnly from '../../shared/access/WriteOnly.vue'
import { Button, Card, EmptyState } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

const { t } = useI18n()
const route = useRoute()
const session = useSessionStore()
const need = computed(() => route.meta.permissions ?? [])
const features = computed(() => route.meta.navItem?.features ?? [])
const access = computed(() => (route.meta.navItem ? accessOf(route.meta.navItem, session) : 'plain'))
</script>

<template>
  <div data-testid="placeholder-page">
    <h1 class="h1">
      {{ route.meta.titleKey ? t(route.meta.titleKey) : '' }}
    </h1>
    <ReadOnlyNotice v-if="access === 'read'" />
    <Card>
      <EmptyState
        :title="t('placeholder.title')"
        :description="t('placeholder.body')"
      />
      <p
        class="need"
        data-testid="required-permissions"
      >
        {{ t('placeholder.required') }}
        <code>{{ need.length > 0 ? need.join(', ') : t('placeholder.none') }}</code>
      </p>
      <!-- 机制演示：每个功能项的档位与按档位显隐的写入口（不做真实表单）。 -->
      <ul
        v-if="features.length > 0"
        class="feats"
        data-testid="feature-tiers"
      >
        <li
          v-for="f in features"
          :key="f"
          :data-testid="`feature-${f}`"
        >
          <code>{{ f }}</code>
          <TierBadge :tier="session.tierOf(f)" />
          <WriteOnly
            :feature="f"
            :notice="false"
          >
            <Button :data-testid="`write-demo-${f}`">
              {{ t('placeholder.writeDemo') }}
            </Button>
          </WriteOnly>
        </li>
      </ul>
      <p
        v-else
        class="need"
      >
        {{ t('placeholder.noFeatures') }}
      </p>
    </Card>
  </div>
</template>

<style scoped>
.h1 {
  margin: 0 0 var(--sp-4);
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.feats {
  display: grid;
  gap: var(--sp-2);
  margin: var(--sp-3) 0 0;
  padding: 0;
  list-style: none;
}
.feats li {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}
.need {
  margin: var(--sp-3) 0 0;
  text-align: center;
  color: var(--text-2);
}
</style>
