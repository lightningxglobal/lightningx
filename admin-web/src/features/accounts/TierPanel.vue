<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Button, Input, StatusPill } from '../../shared/ui/index.ts'
import type { TierSource } from './useTier.ts'

// 『账户等级』卡的读视图：输入账户号读等级（risk.read）；当前等级、是否固定、固定记录（操作人／原因／时间）、规则计算等级、规则版本。
// 具名状态（not_supported→「等级服务暂不支持」等）是状态不是错误。写按钮只在 canWrite（功能项 tier.pin 写档）且读到了等级时出现，点了交给页面走危险操作流程。
const props = defineProps<{ tier: TierSource; canWrite: boolean }>()
const emit = defineEmits<{ pin: []; unpin: [] }>()
const { t } = useI18n()

const s = computed(() => props.tier.status.value)
const d = computed(() => props.tier.data.value)
const ok = computed(() => s.value === 'ok' && d.value !== null)
const dash = '—'
</script>

<template>
  <div
    data-testid="tier-panel"
    :data-status="s"
  >
    <form
      class="row"
      @submit.prevent="tier.load()"
    >
      <Input
        :model-value="tier.account.value"
        :label="t('accounts.tier.account')"
        :hint="t('accounts.fields.accountHint')"
        autocomplete="off"
        data-testid="tier-account"
        @update:model-value="tier.setAccount($event)"
      />
      <Button
        variant="primary"
        type="submit"
        :disabled="!tier.inputOk.value || s === 'loading'"
        data-testid="tier-load"
      >
        {{ t('accounts.tier.load') }}
      </Button>
    </form>
    <p
      v-if="s === 'idle'"
      class="muted"
      data-testid="tier-idle"
    >
      {{ t('accounts.tier.idle') }}
    </p>
    <p
      v-else-if="s === 'loading'"
      class="muted"
    >
      {{ t('accounts.tier.loading') }}
    </p>
    <Banner
      v-else-if="s !== 'ok'"
      :variant="s === 'not_supported' ? 'info' : 'warn'"
      :data-testid="`tier-${s}`"
    >
      {{ t(`accounts.tier.status.${s}`, { reason: d?.unavailable ?? '' }) }}
    </Banner>
    <template v-else-if="ok && d">
      <dl
        class="grid"
        data-testid="tier-result"
      >
        <div>
          <dt>{{ t('accounts.tier.current') }}</dt>
          <dd
            class="mono"
            data-testid="tier-current"
          >
            {{ d.tier ?? dash }}
            <span v-if="d.assignment_status === 'default_zero'">{{ t('accounts.tier.defaultZero') }}</span>
          </dd>
        </div>
        <div>
          <dt>{{ t('accounts.tier.pinned') }}</dt>
          <dd data-testid="tier-pinned">
            <StatusPill
              :status="d.pinned ? 'stale' : 'neutral'"
              :label="d.pinned ? t('accounts.tier.pinnedYes') : t('accounts.tier.pinnedNo')"
            />
          </dd>
        </div>
        <div>
          <dt>{{ t('accounts.tier.computed') }}</dt>
          <dd
            class="mono"
            data-testid="tier-computed"
          >
            {{ d.computed_tier ?? dash }}
          </dd>
        </div>
        <div>
          <dt>{{ t('accounts.tier.rules') }}</dt>
          <dd
            class="mono"
            data-testid="tier-rules"
          >
            {{ d.rules_version ?? dash }}
          </dd>
        </div>
      </dl>
      <p
        v-if="d.pinned && d.pin"
        class="pin"
        data-testid="tier-pin-record"
      >
        {{ t('accounts.tier.pinRecord', { operator: d.pin.operator ?? dash, reason: d.pin.reason ?? dash, at: d.pin.at ?? dash }) }}
      </p>
      <p
        class="muted"
        data-testid="tier-asof"
      >
        {{ t('reads.asOf', { asOf: d.as_of ?? dash, source: d.source ?? dash }) }}
      </p>
      <div
        v-if="canWrite"
        class="btns"
      >
        <Button
          variant="danger"
          data-testid="open-pinTier"
          @click="emit('pin')"
        >
          {{ t('danger.actions.pinTier.entry') }}
        </Button>
        <Button
          v-if="d.pinned"
          data-testid="open-unpinTier"
          @click="emit('unpin')"
        >
          {{ t('danger.actions.unpinTier.entry') }}
        </Button>
      </div>
    </template>
  </div>
</template>

<style scoped>
.row {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
.muted {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: 13px;
}
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
  gap: var(--sp-3);
  margin: 0 0 var(--sp-3);
}
.grid dt {
  color: var(--muted);
  font-size: 12px;
}
.grid dd {
  margin: 2px 0 0;
  font-size: 16px;
}
.mono {
  font-family: var(--font-mono);
}
.pin {
  margin: 0 0 var(--sp-2);
  font-size: 14px;
}
.btns {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-3);
}
</style>
