<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { formatUtcInstant } from '../../shared/format/time.ts'
import { StatusPill } from '../../shared/ui/index.ts'
import { HEALTH_PILL, isStaleCheck, relativeTime, shortValue, type MemberHealth, type SubsystemHealthView } from './health.ts'
import type { RegMember } from './subsystemModel.ts'

// 一个子系统的健康：状态（文字＋颜色＋图标）、探测错误具名、since、原因、摘要键值、检查时间；多成员列成员表，不合计。
// 摘要里的长值（摘要、哈希）缩成头 8 尾 4，完整值在 title 与 aria-label 里；键列可折行，值列留够 16 个字符不在词中间断开。
// 来自子系统的文本（reasons、details、source）只用 {{ }} 纯文本插值，不用 v-html；控制字符已在 health.ts 里换成占位符。
// reg: registration members keyed by address (host:port). A health member is tied to its registration by source, not by position.
const props = defineProps<{ id: string; health: SubsystemHealthView; reg?: Record<string, RegMember> }>()
const regOf = (m: MemberHealth) => (m.source ? props.reg?.[m.source] : undefined)
const { t, locale } = useI18n()
const dash = '—'
const statusText = (m: MemberHealth) => t(`subsystems.hl.status.${m.status}`)
const errText = (m: MemberHealth) => (m.probeError ? t(`subsystems.hl.probeError.${m.probeError}`) : '')
const sinceText = (m: MemberHealth) => relativeTime(m.since, Date.now(), locale.value) ?? dash
const checkedText = (m: MemberHealth) => formatUtcInstant(m.checkedAt)
const tid = (s: string) => `health-${s}-${props.id}`
</script>

<template>
  <div
    class="hl"
    :data-testid="`health-${id}`"
    :data-status="health.status"
  >
    <div class="top">
      <span :data-testid="tid('status')">
        <StatusPill
          :status="HEALTH_PILL[health.status]"
          :label="statusText(health)"
        />
      </span>
      <span
        v-if="health.probeError"
        class="err"
        :data-testid="tid('probe-error')"
        :data-probe-error="health.probeError"
      >{{ errText(health) }}</span>
    </div>
    <dl class="dl">
      <dt>{{ t('subsystems.hl.since') }}</dt>
      <dd :data-testid="tid('since')">
        {{ sinceText(health) }}
      </dd>
      <dt>{{ t('subsystems.hl.checkedAt') }}</dt>
      <dd :data-testid="tid('checked')">
        <time v-if="checkedText(health)" :datetime="health.checkedAt">{{ checkedText(health) }}</time>
        <template v-else>{{ dash }}</template>
        <span
          v-if="checkedText(health) && isStaleCheck(health.checkedAt, Date.now())"
          class="stale"
          :data-testid="tid('stale')"
        >▲ {{ t('subsystems.hl.stale') }}</span>
      </dd>
    </dl>
    <template v-if="health.members.length === 0">
      <div
        v-if="health.reasons.length > 0"
        :data-testid="tid('reasons')"
      >
        <span class="cap">{{ t('subsystems.hl.reasons') }}</span>
        <ul class="list">
          <li
            v-for="(r, i) in health.reasons"
            :key="i"
          >
            {{ r }}
          </li>
        </ul>
      </div>
      <div
        v-if="health.details.length > 0"
        :data-testid="tid('details')"
      >
        <span class="cap">{{ t('subsystems.hl.details') }}</span>
        <dl class="dl kv">
          <template
            v-for="[k, v] in health.details"
            :key="k"
          >
            <dt>
              {{ k }}
            </dt>
            <dd>
              <span
                v-if="shortValue(v) !== v"
                class="short"
                tabindex="0"
                :title="v"
                :aria-label="v"
              >{{ shortValue(v) }}</span>
              <template v-else>
                {{ v }}
              </template>
            </dd>
          </template>
        </dl>
        <p
          v-if="health.detailsTruncated"
          class="muted"
          :data-testid="tid('truncated')"
        >
          {{ t('subsystems.hl.detailsTruncated') }}
        </p>
      </div>
    </template>
    <div
      v-else
      :data-testid="tid('members')"
    >
      <span class="cap">{{ t('subsystems.hl.members') }}</span>
      <table class="members">
        <caption class="sr">
          {{ t('subsystems.hl.members') }}
        </caption>
        <thead>
          <tr>
            <th scope="col">
              {{ t('subsystems.hl.source') }}
            </th>
            <th scope="col">
              {{ t('subsystems.hl.statusCol') }}
            </th>
            <th scope="col">
              {{ t('subsystems.hl.note') }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="(m, i) in health.members"
            :key="i"
            :data-testid="`health-member-${id}-${i}`"
            :data-status="m.status"
          >
            <td class="mono">
              {{ m.source || dash }}
              <span
                v-if="regOf(m)"
                class="memo tag"
                :data-testid="`health-member-reg-${id}-${i}`"
                :data-state="regOf(m)!.state"
              >{{ t('subsystems.reg.memberTag', { member: regOf(m)!.member, state: t(`subsystems.reg.state.${regOf(m)!.state}`) }) }}</span>
            </td>
            <td>
              <StatusPill
                :status="HEALTH_PILL[m.status]"
                :label="statusText(m)"
              />
            </td>
            <td>
              <span v-if="m.probeError">{{ errText(m) }}</span>
              <span v-if="checkedText(m)" class="memo">
                {{ t('subsystems.hl.checkedAt') }} <time :datetime="m.checkedAt">{{ checkedText(m) }}</time>
              </span>
              <span
                v-for="(r, j) in m.reasons"
                :key="`r${j}`"
                class="memo"
              >{{ r }}</span>
              <span
                v-for="[k, v] in m.details"
                :key="`d${k}`"
                class="memo mono"
                :title="shortValue(v) !== v ? v : undefined"
              >{{ k }}={{ shortValue(v) }}</span>
              <span v-if="m.detailsTruncated">{{ t('subsystems.hl.detailsTruncated') }}</span>
            </td>
          </tr>
        </tbody>
      </table>
      <p class="muted">
        {{ t('subsystems.hl.membersNote') }}
      </p>
    </div>
  </div>
</template>

<style scoped>
.stale {
  color: var(--bad);
  margin-left: 6px;
}
.hl {
  display: grid;
  gap: var(--sp-2);
}
.top {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sp-2);
}
.err,
.muted,
.cap {
  color: var(--muted);
}
.muted {
  margin: 0;
}
.cap {
  font-size: var(--fs-caption);
}
.dl {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-1) var(--sp-3);
  margin: 0;
}
.dl dt {
  color: var(--text-2);
}
.dl dd {
  margin: 0;
  overflow-wrap: anywhere;
}
.kv {
  grid-template-columns: minmax(0, max-content) minmax(17ch, 1fr);
  font-family: var(--font-mono);
}
.kv dt {
  overflow-wrap: anywhere;
}
.short {
  white-space: nowrap;
  cursor: help;
}
.list {
  margin: 0;
  padding-left: var(--sp-4);
}
.mono {
  font-family: var(--font-mono);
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
.memo {
  display: block;
}
.tag {
  color: var(--muted);
  font-family: var(--font-sans, inherit);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
