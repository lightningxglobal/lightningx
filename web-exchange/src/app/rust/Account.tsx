import { useEffect, useRef, type ReactNode } from 'react'
import { connect, onChange } from '../../api/rust/private'
import { useSession } from '../session/SessionProvider'

export function RustAccount({ children }: { children: ReactNode }) {
  const { session, authLost } = useSession()
  const lost = useRef(authLost)
  lost.current = authLost
  const token = session?.token
  useEffect(() => (token ? connect(token, () => lost.current()) : undefined), [token])
  return children
}

export function useAccountUpdates(reload: () => void) {
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const off = onChange(() => {
      if (!timer)
        timer = setTimeout(() => {
          timer = undefined
          reload()
        }, 250)
    })
    return () => {
      off()
      clearTimeout(timer)
    }
  }, [reload])
}
