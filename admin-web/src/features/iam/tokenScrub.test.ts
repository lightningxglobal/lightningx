import { afterEach, describe, expect, it } from 'vitest'
import { effectScope, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { setApi } from '../../api/index.ts'
import { setIamApi } from '../../api/iam.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { createMockIamApi } from '../../api/mock/iam.ts'
import { useSessionStore } from '../../stores/session.ts'
import { resetUnresolved, UNRESOLVED_KEY } from '../danger/unresolved.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'

afterEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetUnresolved()
})

async function createdAdmin() {
  setActivePinia(createPinia())
  const session = useSessionStore()
  setApi(createMockApi(() => session.loginName))
  setIamApi(createMockIamApi(() => session.loginName, 'normal'))
  await session.login('mock:super-admin', 'demo-password')
  const scope = effectScope()
  const action = scope.run(() => useDangerousAction())
  if (!action) throw new Error('no scope')
  action.begin('createAdmin', { ref: 'INC-1', reason: '入职', payload: { name: 'scrub.one', roles: ['auditor'], note: '', sourcesText: '10.0.0.1' } })
  action.form.typed = 'scrub.one'
  await action.submit()
  return { action, scope }
}
const tokenOf = (a: Awaited<ReturnType<typeof createdAdmin>>['action']): string | undefined => {
  const r = a.result.value
  return r?.ok ? r.response.iam?.password : undefined
}

describe('一次性令牌：只在成功回执的内存里', () => {
  it('提交成功后内存里有令牌；关闭对话框（无论怎么关）就抹掉，但仍记得「签发过」', async () => {
    const { action, scope } = await createdAdmin()
    expect(tokenOf(action)).toMatch(/^adm_/)
    action.close()
    await nextTick()
    expect(tokenOf(action)).toBeUndefined()
    const r = action.result.value
    expect(r?.ok && r.response.iam?.token_issued).toBe(true)
    scope.stop()
  })

  it('点「我已保存」同样抹掉（scrubSecrets）；令牌不在未决请求的存储里', async () => {
    const { action, scope } = await createdAdmin()
    const tok = tokenOf(action) as string
    expect(JSON.stringify({ ...sessionStorage, ...localStorage })).not.toContain(tok)
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toBeNull() // 全部成功：未决记录已清
    action.scrubSecrets()
    expect(tokenOf(action)).toBeUndefined()
    action.scrubSecrets() // 幂等
    scope.stop()
  })
})
