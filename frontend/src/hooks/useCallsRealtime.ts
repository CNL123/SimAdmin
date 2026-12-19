import { useCallback, useEffect, useRef, useState } from 'react'
import type { SimAdminCurrentAPI } from '../api/current'
import type { CallListResponse } from '../api/types'

/**
 * 通话实时订阅。
 *
 * 旧实现每 3 秒 `GET /api/calls` 一次，每次都在服务端触发一轮 ModemManager
 * `ListCalls` + 每通电话一次 `GetAll`，空闲时也照打。
 *
 * 现在改为 SSE：连接只建立一次，服务端在状态真正变化时推一帧。
 * 只有在流不可用（代理/浏览器拦断）时才退回兜底轮询，
 * 兜底间隔也放宽到 30 秒而不是 3 秒。
 */

const FALLBACK_POLL_MS = 30_000
const MAX_RETRY_DELAY_MS = 30_000
const EVENT_SOURCE_URL = '/api/calls/stream'

export type CallsConnectionState = 'connecting' | 'live' | 'degraded'

export interface CallsRealtimeState {
  calls: CallListResponse['calls']
  connection: CallsConnectionState
  version: number
  refresh: () => Promise<void>
}

interface CallsPayload {
  calls?: CallListResponse['calls']
}

function supportsEventSource(): boolean {
  return typeof window !== 'undefined' && typeof window.EventSource !== 'undefined'
}

export function useCallsRealtime(api: Pick<SimAdminCurrentAPI, 'getCalls'>): CallsRealtimeState {
  const [calls, setCalls] = useState<CallListResponse['calls']>([])
  const [connection, setConnection] = useState<CallsConnectionState>(() =>
    supportsEventSource() ? 'connecting' : 'degraded',
  )
  const [version, setVersion] = useState(0)
  const lastVersionRef = useRef(0)

  const refresh = useCallback(async () => {
    try {
      const response = await api.getCalls()
      setCalls(response.data?.calls ?? [])
    } catch (error) {
      console.warn('获取通话列表失败:', error)
    }
  }, [api])

  useEffect(() => {
    if (!supportsEventSource()) return undefined

    let source: EventSource | null = null
    let retryTimer: number | undefined
    let attempt = 0
    let disposed = false

    const connect = () => {
      if (disposed) return
      source = new EventSource(EVENT_SOURCE_URL)

      source.addEventListener('open', () => {
        attempt = 0
        setConnection('live')
      })

      source.addEventListener('calls', (event) => {
        const message = event as MessageEvent<string>
        // 版本号单调递增：丢弃乱序/重复帧，避免无谓的重渲染。
        const incoming = Number.parseInt(message.lastEventId || '0', 10)
        if (Number.isFinite(incoming)) {
          if (incoming <= lastVersionRef.current) return
          lastVersionRef.current = incoming
          setVersion(incoming)
        }
        try {
          const payload = JSON.parse(message.data) as CallsPayload
          setCalls(payload.calls ?? [])
        } catch (error) {
          console.warn('解析通话流数据失败:', error)
        }
      })

      source.addEventListener('error', () => {
        setConnection('degraded')
        source?.close()
        source = null
        if (disposed) return
        // 指数退避重连，避免服务重启时把后端打满。
        const delay = Math.min(MAX_RETRY_DELAY_MS, 1000 * 2 ** attempt)
        attempt += 1
        retryTimer = window.setTimeout(connect, delay)
      })
    }

    connect()

    return () => {
      disposed = true
      if (retryTimer !== undefined) window.clearTimeout(retryTimer)
      source?.close()
    }
  }, [])

  // 仅在 SSE 不可用时兜底；正常情况下这里永远不跑。
  const degraded = connection === 'degraded'
  useEffect(() => {
    if (!degraded) return undefined

    let cancelled = false
    const tick = () => {
      if (!cancelled) void refresh()
    }
    tick()
    const timer = window.setInterval(tick, FALLBACK_POLL_MS)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [degraded, refresh])

  return { calls, connection, version, refresh }
}
