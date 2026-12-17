<script setup lang="ts">
import { computed,ref,watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE,getJson } from '../api/http.ts'
import { MARKET_BASE } from '../api/market.ts'
import { useSessionStore } from '../stores/session.ts'
import { Button,Card,Table } from '../shared/ui/index.ts'

const props=defineProps<{ section: 'funds'|'pricing'|'analytics'|'pipes' }>()
const {locale}=useI18n()
const session=useSessionStore()
const cn=computed(()=>locale.value.startsWith('zh'))
const choices=computed(()=>({
  funds: {'commission-balances':cn.value?'成交净手续费汇总（非账户余额）':'Recorded net fees (not a balance)','insurance-ledger':cn.value?'保险基金流水':'Insurance ledger','fund-policy':cn.value?'基金余额与数据库策略':'Fund balance and database policy',transfer:cn.value?'划转':'Transfers',deposit:cn.value?'充值':'Deposits',withdrawal:cn.value?'提现':'Withdrawals'},
  analytics:{volume:cn.value?'按日成交和手续费':'Daily trades and fees','fill-gaps':cn.value?'成交双边核对':'Fill reconciliation',wallet:cn.value?'已结算划转与钱包流水核对':'Settled transfers vs wallet journal'},
  pricing:{prices:cn.value?'指数与标记价':'Index and mark prices',funding:cn.value?'资金费率':'Funding rates'},
  pipes:{subsystems:cn.value?'数据链路与目录同步':'Data flow and catalog status'},
}[props.section] as Record<string,string>))
const name=ref(Object.keys(choices.value)[0] ?? '')
const symbol=ref('')
const now=Date.now()
const start=ref(new Date(now-86400000).toISOString().slice(0,19))
const end=ref(new Date(now).toISOString().slice(0,19))
const busy=ref(false)
const failed=ref(false)
const at=ref('')
const truncated=ref(false)
type Row=Record<string,string>
const rows=ref<Row[]>([])
const columns=computed(()=>Array.from(new Set(rows.value.flatMap(row=>Object.keys(row))),key=>({key,label:key.replaceAll('_',' ')})))
watch([name,start,end,symbol],()=>{rows.value=[];at.value='';failed.value=false})
function utc(value:string) {
 return value.length===16 ? value+':00Z' : value+'Z'
}
function url(){
 const key=name.value
 if(props.section==='pricing')return MARKET_BASE+'/'+key+(symbol.value?'?symbol='+encodeURIComponent(symbol.value):'')
 if(props.section==='analytics'||key==='fund-policy'){
  const q=new URLSearchParams({from:utc(start.value),to:utc(end.value)})
  if(key!=='wallet' && symbol.value) q.set('symbol',symbol.value)
  return ADMIN_BASE+'/reports/'+key+'?'+q
 }
 if(['withdrawal','deposit','transfer'].includes(key))return ADMIN_BASE+'/fund-requests?limit=200&kind='+key
 return ADMIN_BASE+'/'+key+(key==='insurance-ledger'?'?limit=200':'')
}
async function load(){
 if(busy.value)return
 busy.value=true
 rows.value=[];failed.value=false;at.value=''
 try{
  const data=await getJson(url(),{}) as Record<string,unknown>
  const values=(data.items ?? data.funding ?? data.subsystems ?? [data]) as Record<string,unknown>[]
  rows.value=values.map(row=>{
   const health=row.health as Record<string,unknown>|undefined
   const fields=props.section==='pipes'?{instance:row.id,status:health?.status,checked_at:health?.checked_at, ...health?.details as Row}:row
   return Object.fromEntries(Object.entries(fields).map(([k,v])=>[k,v==null?'—':String(v)]))
  })
  at.value=String(data.queried_at??data.as_of??new Date().toISOString())
  truncated.value=data.truncated===true|| (props.section==='funds'&&values.length>=200)
 }catch(e){failed.value=true;session.handleApiError(e)}finally{busy.value=false}
}
</script>
<template>
  <Card data-testid="rust-reports">
    <h2>{{ choices[name] }}</h2>
    <form @submit.prevent="load">
      <fieldset :disabled="busy">
        <label v-if="section!=='pipes'">{{ cn?'报表':'Report' }}<select v-model="name"><option
          v-for="(label,key) in choices"
          :key="key"
          :value="key"
        >{{ label }}</option></select></label>
        <template v-if="section==='analytics'">
          <label>{{ cn?'起始':'From' }} UTC<input
            v-model="start"
            required
            type="datetime-local"
            step="1"
          ></label>
          <label>{{ cn?'截止（不含）':'Until (exclusive)' }} UTC<input
            v-model="end"
            required
            type="datetime-local"
            step="1"
          ></label>
        </template>
        <label v-if="section==='pricing'||(section==='analytics'&&name!=='wallet')">{{ cn?'合约':'Instrument' }}<input
          v-model.trim="symbol"
          :required="name==='prices'"
          pattern="[A-Za-z0-9_]{1,16}"
          placeholder="BTC_USDT"
        ></label>
        <Button type="submit">
          {{ cn?'查询':'Query' }}
        </Button>
      </fieldset>
    </form>
    <p v-if="section==='pipes'">
      {{ cn?'显示管理缓存。未上报的分区积压、Aeron 背压、延迟及采集速率未知。':'Cached probes. Unreported partition lag, Aeron backpressure, latency and rates are unknown.' }}
    </p>
    <p v-if="section==='analytics'">
      {{ cn?'数据库投影，入库进度未知。按 UTC 日和合约去重成交号，手续费按成交明细求和。区间边界可能截断单侧成交。钱包核对不代表 OMS 实时余额。':'Database projection, watermark unknown. Unique trade IDs per UTC day and instrument, fees per fill. A window may exclude one leg. Wallet checks exclude live OMS balances.' }}
    </p>
    <p v-if="section==='pricing'">
      {{ cn?'来自公共网关。价格新鲜度未知。费率 e9 表示十亿分之一。':'Public gateway. Price freshness unknown. Rate unit is 1e-9.' }}
    </p>
    <p v-if="name==='fund-policy'">
      {{ cn?'当前数据库策略，各实例生效情况未知。':'Current database policy. Instance adoption unknown.' }}
    </p>
    <p
      v-if="failed"
      role="alert"
    >
      {{ cn?'查询不可用，请检查权限、服务和查询条件。':'Unavailable. Check permissions, service and filters.' }}
    </p>
    <template v-if="at">
      <p>{{ at }} {{ truncated?(cn?'仅展示前 200 行':'First 200 rows only'):'' }}</p>
      <Table
        v-if="rows.length"
        :columns="columns"
        :rows="rows"
        :caption="choices[name] ?? ''"
      />
      <p v-else>
        {{ cn?'没有记录':'No records' }}
      </p>
    </template>
  </Card>
</template>
<style scoped>
fieldset { display: flex; flex-wrap: wrap; gap: 12px; align-items: end; padding: 12px 0; border: 0; }
label { display: grid; gap: 4px; }
</style>
