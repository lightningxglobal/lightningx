<script setup lang="ts">
import { useSessionStore } from '../../stores/session.ts'
import FinancialReconciliationBlock from './FinancialReconciliationBlock.vue'
import RiskFundSections from './RiskFundSections.vue'

const session = useSessionStore()
</script>

<template>
  <RiskFundSections v-if="session.hasAny(['risk.read']) && session.canRead('risk.view')" />
  <FinancialReconciliationBlock v-if="session.hasAny(['reconcile.read']) && session.canRead('reconcile.view')" />
</template>
