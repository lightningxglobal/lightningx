<script setup lang="ts">
import OmsAccount from '../accounts/OmsAccount.vue'
import AccountRecords from '../accounts/AccountRecords.vue'
import { useSessionStore } from '../../stores/session.ts'
import FinancialReconciliationBlock from './FinancialReconciliationBlock.vue'
import RiskFundSections from './RiskFundSections.vue'

const session = useSessionStore()
</script>

<template>
  <OmsAccount v-if="session.hasAny(['risk.read'])" />
  <AccountRecords
    v-if="session.hasAny(['risk.read'])"
    funds
  />
  <RiskFundSections v-if="session.hasAny(['risk.read']) && session.canRead('risk.view')" />
  <FinancialReconciliationBlock v-if="session.hasAny(['reconcile.read']) && session.canRead('reconcile.view')" />
</template>
