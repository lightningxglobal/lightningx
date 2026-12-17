<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import WriteOnly from '../../shared/access/WriteOnly.vue'
import { Button, Card } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import type { ActionId } from './actions.ts'

// 一页里按功能项分区的写入口：每区一张卡，写档才显示按钮；读档只读（页面顶部有只读提示）；
// 同页另有写档时，没有写权限的区写「无权限」。档位只决定显隐，权威在后端（被拒＝2014）。
export interface ActionSection {
  key: string
  feature: string
  actions: ActionId[]
  // 这一区目前没有后端接口：只写说明，不给入口
  noRoute?: boolean
  danger?: ActionId
}
const props = defineProps<{ ns: string; sections: ActionSection[]; anyWrite: boolean }>()
const emit = defineEmits<{ begin: [id: ActionId] }>()
const { t } = useI18n()
const session = useSessionStore()
</script>

<template>
  <template
    v-for="s in props.sections"
    :key="s.key"
  >
    <Card
      v-if="!(s.noRoute && session.tierOf(s.feature) === 'none')"
      pad="lg"
      :data-testid="`section-${s.key}`"
    >
      <h2 class="h2">
        {{ t(`${ns}.sections.${s.key}.title`) }}
      </h2>
      <p class="desc">
        {{ t(`${ns}.sections.${s.key}.desc`) }}
      </p>
      <p
        v-if="s.noRoute"
        class="noroute"
        :data-testid="`noroute-${s.key}`"
      >
        {{ t(`${ns}.sections.${s.key}.noRoute`) }}
      </p>
      <WriteOnly
        v-else
        :feature="s.feature"
        :notice="false"
      >
        <div class="btns">
          <Button
            v-for="id in s.actions"
            :key="id"
            :variant="id === s.danger ? 'danger' : 'secondary'"
            :data-testid="`open-${id}`"
            @click="emit('begin', id)"
          >
            {{ t(`danger.actions.${id}.entry`) }}
          </Button>
        </div>
      </WriteOnly>
      <p
        v-if="!s.noRoute && session.tierOf(s.feature) !== 'write' && anyWrite"
        class="noaccess"
        :data-testid="`noaccess-${s.key}`"
      >
        {{ t(`${ns}.noAccess`) }}
      </p>
    </Card>
  </template>
</template>

<style scoped>
.h2 {
  margin: 0 0 4px;
  font-size: 16px;
}
.desc {
  margin: 0 0 var(--sp-3);
  color: var(--text-2);
  font-size: 14px;
}
.btns {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-3);
}
.noaccess,
.noroute {
  margin: 0;
  color: var(--muted);
  font-size: 13px;
}
</style>
