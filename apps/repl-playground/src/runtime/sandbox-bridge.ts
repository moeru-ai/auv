import type { DuplexCall, RunnerRouteOptions, Transport } from '@auv-js/sdk'
import type { BridgedCallEnd, BridgedError, RpcCallStart } from '@auv-js/sdk/transport/recording'

import { AuvConnection, createRunnerClient, runnerHttpBinding, runnerRouteHeaders } from '@auv-js/sdk'
import { bridgedError, recordDuplexCall, recordUnaryCall, remoteError } from '@auv-js/sdk/transport/recording'
import { base64Decode, base64Encode } from '@bufbuild/protobuf/wire'

export interface SandboxGlobal {
  execute: (input: unknown, context: { signal: AbortSignal }) => Promise<unknown>
  name: string
}

type RecordCall = (start: Required<RpcCallStart>) => Promise<((end: BridgedCallEnd) => void) | undefined>

interface RunnerAccess {
  route: RunnerRouteOptions
  target: { headers?: HeadersInit, transport: Transport }
}
type RunnerReply = StreamNextReply | StreamOpenReply | StreamVoidReply | UnaryReply
interface Stream {
  call: DuplexCall
  end: BridgedCallEnd
  method: string
  reader: AsyncIterator<Uint8Array>
  recorded?: ReturnType<RecordCall>
}
interface StreamControlRequest { id: number, op: 'close' | 'halfClose' }
type StreamNextReply = { body: null | string } | { error: BridgedError }

interface StreamNextRequest { id: number, op: 'next' }

type StreamOpenReply = { error: BridgedError } | { id: number }

interface StreamOpenRequest { method: string, op: 'open' }

interface StreamSendRequest { body: string, id: number, op: 'send' }
interface StreamVoidReply { error?: BridgedError }
type UnaryReply = { body: string } | { error: BridgedError } | { json: string }
interface UnaryRequest { body: string, jsonBody: string, method: string, op: 'unary' }

declare function runnerCall(request: UnaryRequest): Promise<UnaryReply>
declare function runnerCall(request: StreamOpenRequest): Promise<StreamOpenReply>
declare function runnerCall(request: StreamNextRequest): Promise<StreamNextReply>
declare function runnerCall(request: StreamControlRequest | StreamSendRequest): Promise<StreamVoidReply>
declare function sandboxWait(delay: number): Promise<null>

const DRIVER_METHOD_PATTERN = /^\/auv\.api\.driver\.(?:\w+\.)+[A-Za-z]\w*\/[A-Za-z]\w*$/

/** Runner client inside QuickJS that tunnels SDK calls across `runnerCall` and preserves SDK errors. */
export function createSandboxRunner() {
  return createRunnerClient(new AuvConnection({
    close() {},
    async connect() {},
    async duplex({ method }) {
      const opened = await runnerCall({ method, op: 'open' })
      if ('error' in opened)
        throw remoteError(opened.error)
      const { id } = opened
      async function close() {
        await runnerCall({ id, op: 'close' })
      }
      return {
        close,
        async halfClose() {
          const reply = await runnerCall({ id, op: 'halfClose' })
          if (reply.error)
            throw remoteError(reply.error)
        },
        responses: (async function* () {
          try {
            while (true) {
              const reply = await runnerCall({ id, op: 'next' })
              if ('error' in reply)
                throw remoteError(reply.error)
              if (reply.body === null)
                return
              yield base64Decode(reply.body)
            }
          }
          finally {
            await close()
          }
        })(),
        async send(body) {
          const reply = await runnerCall({ body: base64Encode(body), id, op: 'send' })
          if (reply.error)
            throw remoteError(reply.error)
        },
      }
    },
    async unary({ body, decodeJson, jsonBody, method }) {
      const reply = await runnerCall({ body: base64Encode(body), jsonBody, method, op: 'unary' })
      if ('error' in reply)
        throw remoteError(reply.error)
      return 'json' in reply ? decodeJson(reply.json) : base64Decode(reply.body)
    },
  }), { runnerClass: 'auv.core.local' })
}

/** Host-side bridge forwarding QuickJS `runnerCall` RPCs to the selected Runner while recording them. */
export function createSandboxRunnerHost(access: RunnerAccess | undefined, runSignal: AbortSignal, record: RecordCall) {
  const lifetime = new AbortController()
  const pending = new Set<Promise<unknown>>()
  const streams = new Map<number, Stream>()
  const headers = access && runnerRouteHeaders(access.route, access.target.headers)
  let nextId = 0

  async function closeStream(id: number, cause?: unknown) {
    const stream = streams.get(id)
    if (!stream)
      return
    streams.delete(id)
    try {
      await stream.call.close({})
      await stream.reader.return?.()
    }
    finally {
      if (cause !== undefined)
        stream.end.error ??= bridgedError(cause)
      const finish = await stream.recorded
      finish?.(stream.end)
    }
  }

  async function dispatch(request: unknown, signal: AbortSignal): Promise<RunnerReply> {
    if (!request || typeof request !== 'object' || Array.isArray(request))
      throw new TypeError('Invalid Runner request.')
    const input = request as Partial<Record<string, unknown>>
    const { op } = input

    if (op === 'unary' || op === 'open') {
      if (typeof input.method !== 'string' || !DRIVER_METHOD_PATTERN.test(input.method))
        throw new TypeError('Invalid Runner method.')
      if (!access || !headers)
        return { error: bridgedError(new Error('AUV SDK calls need a Device or the mock desktop.')) }
      const { transport } = access.target
      const options = { headers, method: input.method, signal }
      const end: BridgedCallEnd = { exchange: [] }

      if (op === 'open') {
        try {
          const call = recordDuplexCall(await transport.duplex(options), end)
          if (signal.aborted) {
            await call.close({})
            signal.throwIfAborted()
          }
          const id = ++nextId
          streams.set(id, { call, end, method: input.method, reader: call.responses[Symbol.asyncIterator]() })
          return { id }
        }
        catch (error) {
          if (signal.aborted)
            throw error
          return { error: bridgedError(error) }
        }
      }

      if (typeof input.body !== 'string' || typeof input.jsonBody !== 'string')
        throw new TypeError('Invalid Runner request body.')

      const body = base64Decode(input.body)
      const finish = await record({ body, method: input.method })
      const [, service, operation] = input.method.split('/')
      try {
        const response = await recordUnaryCall(transport, {
          ...options,
          body,
          decodeJson: () => new Uint8Array(),
          http: runnerHttpBinding(service, operation),
          jsonBody: input.jsonBody,
        }, end)
        return end.json === undefined ? { body: base64Encode(response) } : { json: end.json }
      }
      catch (error) {
        if (signal.aborted)
          throw error
        return { error: end.error ?? bridgedError(error) }
      }
      finally {
        finish?.(end)
      }
    }

    if (typeof input.id !== 'number' || !Number.isSafeInteger(input.id))
      throw new TypeError('Invalid Runner stream ID.')
    if (op === 'close') {
      await closeStream(input.id)
      return {}
    }

    const stream = streams.get(input.id)
    if (!stream)
      return { error: bridgedError(new Error('The Runner stream is closed.')) }

    try {
      switch (op) {
        case 'halfClose':
          await stream.call.halfClose()
          return {}
        case 'next': {
          const next = await stream.reader.next()
          return { body: next.done ? null : base64Encode(next.value) }
        }
        case 'send': {
          if (typeof input.body !== 'string')
            throw new TypeError('Invalid Runner stream message.')
          const body = base64Decode(input.body)
          stream.recorded ??= record({ body, method: stream.method })
          await stream.recorded
          signal.throwIfAborted()
          await stream.call.send(body)
          return {}
        }
      }
    }
    catch (error) {
      await closeStream(input.id, error)
      if (signal.aborted)
        throw error
      return { error: bridgedError(error) }
    }
    throw new TypeError('Invalid Runner stream operation.')
  }

  return {
    async close() {
      lifetime.abort()
      const cause = runSignal.aborted ? runSignal.reason : lifetime.signal.reason
      await Promise.allSettled([...Array.from(streams.keys(), id => closeStream(id, cause)), ...pending])
    },
    globals: [{
      async execute(request: unknown, context: { signal: AbortSignal }) {
        const signal = AbortSignal.any([context.signal, runSignal, lifetime.signal])
        signal.throwIfAborted()
        const result = dispatch(request, signal)
        pending.add(result)
        return result.finally(() => pending.delete(result))
      },
      name: 'runnerCall',
    }],
  }
}

/** Host-side timer global kept separate from the AUV Runner RPC bridge. */
export function createSandboxTimerGlobal(runSignal: AbortSignal): SandboxGlobal {
  return {
    async execute(delay: unknown, context: { signal: AbortSignal }): Promise<null> {
      const signal = AbortSignal.any([context.signal, runSignal])
      signal.throwIfAborted()
      if (typeof delay !== 'number' || !Number.isFinite(delay) || delay < 0)
        throw new TypeError('Invalid timer delay.')
      return await wait(delay, signal)
    },
    name: 'sandboxWait',
  }
}

/** Installs `setTimeout` / `clearTimeout` in QuickJS backed by the host `sandboxWait` global. */
export function installSandboxTimers(): void {
  const timers = new Set<number>()
  let nextTimer = 0
  Object.assign(globalThis, {
    clearTimeout: (id: number) => timers.delete(id),
    setTimeout(callback: () => void, delay = 0) {
      const id = ++nextTimer
      timers.add(id)
      void sandboxWait(delay).then(() => {
        if (timers.delete(id))
          callback()
      }, () => timers.delete(id))
      return id
    },
  })
}

function wait(delay: number, signal: AbortSignal): Promise<null> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', abort)
      resolve(null)
    }, delay)
    function abort() {
      clearTimeout(timer)
      reject(signal.reason)
    }
    signal.addEventListener('abort', abort, { once: true })
  })
}
