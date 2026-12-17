<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { StatusPill } from '../../shared/ui/index.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { relativeTime, shortValue } from './health.ts'
import { REG_PILL, type RegistrationView } from './subsystemModel.ts'

// Registration of one row whose members register themselves: the row state, and per member its state, the address it
// registered and when it last registered. The state only says whether re-registrations arrive; health is the block below.
// Member names and addresses are self-reported: plain {{ }} interpolation only, never v-html.
const props = defineProps<{ id: string; registration: RegistrationView }>()
const { t, locale } = useI18n()
const dash = '—'
const tid = (s: string) => `reg-${s}-${props.id}`
const lastText = (iso: string) => relativeTime(iso, Date.now(), locale.value) ?? dash
</script>

<template>
  <div
    class="reg"
    :data-testid="`reg-${id}`"
    :data-state="registration.state"
  >
    <div class="top">
      <span class="cap">{{ t('subsystems.reg.title') }}</span>
      <span :data-testid="tid('state')">
        <StatusPill
          :status="REG_PILL[registration.state]"
          :label="t(`subsystems.reg.state.${registration.state}`)"
        />
      </span>
    </div>
    <p
      v-if="registration.state !== 'registered'"
      class="muted"
      :data-testid="tid('note')"
    >
      {{ t(`subsystems.reg.legend.${registration.state}`) }}
    </p>
    <table
      v-if="registration.members.length > 0"
      class="members"
      :data-testid="tid('members')"
    >
      <caption class="sr">
        {{ t('subsystems.reg.members') }}
      </caption>
      <thead>
        <tr>
          <th scope="col">
            {{ t('subsystems.reg.member') }}
          </th>
          <th scope="col">
            {{ t('subsystems.reg.stateCol') }}
          </th>
          <th scope="col">
            {{ t('subsystems.reg.address') }}
          </th>
          <th scope="col">
            {{ t('subsystems.reg.last') }}
          </th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="m in registration.members"
          :key="m.member"
          :data-testid="`reg-member-${id}-${m.member}`"
          :data-state="m.state"
        >
          <td class="mono">
            {{ m.member }}
          </td>
          <td>
            <StatusPill
              :status="REG_PILL[m.state]"
              :label="t(`subsystems.reg.state.${m.state}`)"
            />
          </td>
          <td class="mono">
            <span
              v-if="shortValue(m.base) !== m.base"
              class="short"
              tabindex="0"
              :title="m.base"
              :aria-label="m.base"
            >{{ shortValue(m.base) }}</span>
            <template v-else>
              {{ m.base }}
            </template>
          </td>
          <td :title="formatInstant(m.last, locale)">
            {{ lastText(m.last) }}
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.reg {
  display: grid;
  gap: var(--sp-2);
}
.top {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sp-2);
}
.cap,
.muted {
  color: var(--muted);
}
.cap {
  font-size: var(--fs-caption);
}
.muted {
  margin: 0;
}
.mono {
  font-family: var(--font-mono);
}
.short {
  white-space: nowrap;
  cursor: help;
}
.members {
  width: 100%;
  border-collapse: collapse;
  font-size: var(--fs-table);
}
.members th,
.members td {
  padding: var(--sp-1) var(--sp-2);
  text-align: left;
  vertical-align: top;
  border-top: 1px solid var(--hairline);
  overflow-wrap: anywhere;
}
.members th {
  color: var(--muted);
  font-weight: var(--fw-medium);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
