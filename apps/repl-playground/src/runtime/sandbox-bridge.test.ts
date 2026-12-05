import type { DuplexCall } from '@auv-js/sdk'

import { AuvRpcError } from '@auv-js/sdk'
import { base64Encode } from '@bufbuild/protobuf/wire'
import { expect, it, onTestFinished, vi } from 'vitest'

import { createSandboxRunner, createSandboxRunnerHost, createSandboxTimerGlobal } from './sandbox-bridge'

const method = '/auv.api.driver.v1.WindowService/ScrollWindowUntil'
const begin = Uint8Array.of(10, 1, 2)
const update = Uint8Array.of(18, 1, 3)
const stop = Uint8Array.of(26, 1, 1)

function fixture(
  open: (signal: AbortSignal | undefined) => DuplexCall,
  unaryImpl: () => Promise<Uint8Array> = async () => update,
) {
  const execution = new AbortController()
  const duplex = vi.fn(async ({ signal }: { signal?: AbortSignal }) => open(signal))
  const unary = vi.fn(unaryImpl)
  const finish = vi.fn()
  const record = vi.fn(async () => finish)
  const host = createSandboxRunnerHost({
    route: { deviceId: 'device', runId: 'run', runnerClass: 'auv.core.local' },
    target: { transport: { close() {}, async connect() {}, duplex, unary } },
  }, execution.signal, record)
  onTestFinished(host.close)
  const [binding] = host.globals
  const context = { signal: execution.signal }
  const execute = (request: unknown) => binding!.execute(request, context)
  return { duplex, execute, execution, finish, record, unary }
}

it('records a unary call and cancels timers through the separate timer global', async () => {
  const { execute, execution, finish, unary } = fixture(() => {
    throw new Error('Unexpected stream.')
  })
  const unaryMethod = '/auv.api.driver.v1.WindowService/GetWindow'
  const result = await execute({ body: base64Encode(begin), jsonBody: '{}', method: unaryMethod, op: 'unary' })
  expect(result).toEqual({ body: base64Encode(update) })
  expect(unary).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ body: begin, method: unaryMethod }))
  expect(finish).toHaveBeenCalledExactlyOnceWith({
    exchange: [{ request: begin }, { response: update }],
  })

  const timer = createSandboxTimerGlobal(execution.signal)
  const canceled = expect(timer.execute(60_000, { signal: execution.signal })).rejects.toMatchObject({ name: 'AbortError' })
  execution.abort()
  await canceled
})

it('preserves AuvRpcError and rpcCode across the sandbox boundary', async () => {
  const { execute, finish } = fixture(
    () => {
      throw new Error('Unexpected stream.')
    },
    async () => {
      throw new AuvRpcError(5, 'window not found')
    },
  )
  const previous = (globalThis as { runnerCall?: unknown }).runnerCall
  Object.assign(globalThis, { runnerCall: execute })
  onTestFinished(() => {
    if (previous === undefined)
      delete (globalThis as { runnerCall?: unknown }).runnerCall
    else
      Object.assign(globalThis, { runnerCall: previous })
  })

  const runner = createSandboxRunner()
  await expect(runner.windows.resolve({ appName: 'Missing' })).rejects.toSatisfy(
    (error: unknown) => error instanceof AuvRpcError && error.rpcCode === 5 && error.message === 'window not found',
  )
  expect(finish).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    error: { message: 'window not found', name: 'AuvRpcError', rpcCode: 5 },
  }))
})

it('delivers and records interleaved Runner frames as one call', async () => {
  const started = Promise.withResolvers<void>()
  const decided = Promise.withResolvers<void>()
  const close = vi.fn()
  const { duplex, execute, finish, record } = fixture(() => ({
    close,
    halfClose: async () => {},
    responses: (async function* () {
      await started.promise
      yield update
      await decided.promise
    })(),
    async send(body) {
      if (body[0] === begin[0]) {
        expect(body).toEqual(begin)
        started.resolve()
      }
      else {
        expect(body).toEqual(stop)
        decided.resolve()
      }
    },
  }))
  const opened = await execute({ method, op: 'open' }) as { id: number }
  const reading = execute({ id: opened.id, op: 'next' })
  await execute({ body: base64Encode(begin), id: opened.id, op: 'send' })
  await expect(reading).resolves.toEqual({ body: base64Encode(update) })
  await execute({ body: base64Encode(stop), id: opened.id, op: 'send' })
  await expect(execute({ id: opened.id, op: 'next' })).resolves.toEqual({ body: null })
  await execute({ id: opened.id, op: 'close' })

  expect(duplex).toHaveBeenCalledWith(expect.objectContaining({ method }))
  expect(record).toHaveBeenCalledExactlyOnceWith({ body: begin, method })
  expect(finish).toHaveBeenCalledExactlyOnceWith({
    exchange: [{ request: begin }, { response: update }, { request: stop }],
  })
  expect(close).toHaveBeenCalledTimes(1)
})

it('cancels a waiting Runner read and finishes its recording', async () => {
  const waiting = Promise.withResolvers<void>()
  const close = vi.fn()
  const { execute, execution, finish } = fixture(signal => ({
    close,
    halfClose: async () => {},
    responses: (async function* () {
      const aborted = Promise.withResolvers<never>()
      signal?.addEventListener('abort', () => aborted.reject(signal.reason), { once: true })
      waiting.resolve()
      yield await aborted.promise
    })(),
    send: async () => {},
  }))
  const opened = await execute({ method, op: 'open' }) as { id: number }
  await execute({ body: base64Encode(begin), id: opened.id, op: 'send' })
  const reading = execute({ id: opened.id, op: 'next' })
  await waiting.promise
  const canceled = expect(reading).rejects.toMatchObject({ name: 'AbortError' })
  execution.abort()
  await canceled

  expect(finish).toHaveBeenCalledExactlyOnceWith({
    error: expect.objectContaining({ name: 'AbortError' }),
    exchange: [{ request: begin }],
  })
  expect(close).toHaveBeenCalledTimes(1)
})
