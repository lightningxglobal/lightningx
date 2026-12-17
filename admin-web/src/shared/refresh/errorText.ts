import type { RefreshError } from './dataSource.ts'

export function refreshErrorText(t: (key: string, named?: Record<string, unknown>) => string, e: RefreshError): string {
  return t(`refresh.errors.${e.kind}`, { code: e.code ?? '', requestId: e.requestId ?? '' })
}
