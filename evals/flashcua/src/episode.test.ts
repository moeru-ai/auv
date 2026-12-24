import type { EpisodeOptions } from './episode'
import type { Guest, InputReceipt } from './guest'
import type { StubWorker } from './testing/stub-worker'

import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { EpisodeError, runEpisode } from './episode'
import { startStubWorker } from './testing/stub-worker'

// Frame writes wait for `writes.gate`, so a test can hold one open.
const writes = vi.hoisted(() => ({ gate: undefined as Promise<void> | undefined }))
vi.mock('node:fs/promises', async (importOriginal) => {
  const original = await importOriginal<typeof import('node:fs/promises')>()
  return {
    ...original,
    writeFile: async (...args: Parameters<typeof original.writeFile>) => {
      await writes.gate
      return original.writeFile(...args)
    },
  }
})
// Model waits resolve at once; the tests assert the requested duration.
vi.mock('node:timers/promises', async importOriginal => ({
  ...await importOriginal<typeof import('node:timers/promises')>(),
  setTimeout: vi.fn(async () => {}),
}))

const bounds = { height: 1080, width: 1920, x: 0, y: 0 }
let directory: string
let worker: StubWorker | undefined

beforeEach(async () => {
  directory = await mkdtemp(join(tmpdir(), 'flashcua-episode-'))
})
afterEach(async () => {
  writes.gate = undefined
  await worker?.close()
  worker = undefined
  vi.clearAllMocks()
  await rm(directory, { force: true, recursive: true })
})

function episode(guest: EpisodeOptions['guest'], maxSteps: number) {
  return runEpisode({ directory, guest, instruction: 'task', maxSteps, signal: new AbortController().signal, waitMs: 1234, worker: worker!.url })
}

/** A guest whose frame `n` is `jpegs[n]` (the last one repeats) and whose deliveries succeed unless `fail` says otherwise. */
function fakeGuest(jpegs: number[][], fail?: (operation: string) => string | undefined) {
  let reads = 0
  const deliver = vi.fn<Guest['deliver']>(async action => ({ durationMs: 1, error: fail?.(action[0]), operation: action[0] }) satisfies InputReceipt)
  const guest: EpisodeOptions['guest'] = {
    deliver,
    read: async () => {
      const jpeg = new Uint8Array([0xFF, 0xD8, ...jpegs[Math.min(reads, jpegs.length - 1)]!])
      return { bounds, evidence: { bytes: jpeg.length, captureId: `ref-${reads++}`, height: 1080, source: 'one-shot', width: 1920 }, jpeg, timing: { display_ms: 2, fetch_ms: 3 } }
    },
  }
  return { deliver, guest }
}

describe('runEpisode', () => {
  it('keeps one worker session, saves every frame and records receipts until DONE', async () => {
    const replies = [[['move', 0, 500], ['click', 1000, 1000]], [['keys', 'ctrl', 'return'], ['type', '你好'], ['done']]]
    worker = await startStubWorker(({ metadata }) => ({ actions: replies[metadata.step], ril: `ril-${metadata.step}`, timing: { infer_ms: 19 } }))
    const { deliver, guest } = fakeGuest([[1], [2]])

    const result = await episode(guest, 5)

    expect(result.lastAction).toBe('DONE')
    expect(worker.steps.map(step => step.metadata.step)).toEqual([0, 1])
    expect(new Set(worker.steps.map(step => step.metadata.session)).size).toBe(1)
    expect(worker.steps[0]?.metadata.elapsed_ms).toBe(0)
    expect(deliver.mock.calls.map(([action, frameBounds]) => [action, frameBounds])).toEqual([
      [['move', 0, 500], bounds],
      [['click', 1000, 1000], bounds],
      [['keys', 'ctrl', 'return'], bounds],
      [['type', '你好'], bounds],
    ])
    expect(result.steps.map(step => step.inputReceipts.map(receipt => receipt.operation))).toEqual([['move', 'click'], ['keys', 'type']])
    expect(result.steps[1]).toMatchObject({ frame: { captureId: 'ref-1', file: join('frames', '0001.jpg') }, ril: 'ril-1' })
    expect(Object.keys(result.steps[0]!.timing).sort()).toEqual(['display_ms', 'execute_ms', 'fetch_ms', 'infer_ms', 'request_ms', 'save_ms', 'save_wait_ms'])
    expect([...await readFile(join(directory, 'frames', '0001.jpg'))]).toEqual([0xFF, 0xD8, 2])
    // The frame the model saw is the exact JPEG on disk.
    expect([...worker.steps[1]!.jpeg]).toEqual([0xFF, 0xD8, 2])
  })

  it('rejects a malformed batch before delivering its valid prefix', async () => {
    worker = await startStubWorker(() => ({ actions: [['click', 12, 13], ['unsupported']] }))
    const { deliver, guest } = fakeGuest([[1]])

    const result = await episode(guest, 3)

    expect(deliver).not.toHaveBeenCalled()
    expect(result.lastAction).toBeUndefined()
    expect(result.steps).toHaveLength(1)
    expect(result.steps[0]?.stopped).toContain('Rejected')
  })

  it('stops before a third identical action on an unchanged frame', async () => {
    worker = await startStubWorker(() => ({ actions: [['click', 10, 10]] }))
    const { deliver, guest } = fakeGuest([[1]])

    const result = await episode(guest, 5)

    expect(result.steps).toHaveLength(3)
    expect(result.steps[2]?.stopped).toContain('Stopped repeated')
    expect(deliver).toHaveBeenCalledTimes(2)
  })

  it('keeps going when the frame changes under the same action', async () => {
    worker = await startStubWorker(() => ({ actions: [['click', 10, 10]] }))
    const { deliver, guest } = fakeGuest([[1], [2], [3], [4]])

    const result = await episode(guest, 4)

    expect(result.steps.every(step => step.stopped === undefined)).toBe(true)
    expect(deliver).toHaveBeenCalledTimes(4)
  })

  it('pauses for the configured wait without delivering input', async () => {
    worker = await startStubWorker(({ metadata }) => ({ actions: metadata.step === 0 ? [['wait']] : [['fail']] }))
    const { deliver, guest } = fakeGuest([[1], [2]])

    const result = await episode(guest, 3)

    expect(result.lastAction).toBe('FAIL')
    expect(sleep).toHaveBeenCalledOnce()
    expect(vi.mocked(sleep).mock.calls[0]?.[0]).toBe(1234)
    expect(deliver).not.toHaveBeenCalled()
  })

  it('asks the worker while the frame is still being written, and delivers input only after the write', async () => {
    let open!: () => void
    writes.gate = new Promise(resolve => open = resolve)
    let asked!: () => void
    const workerAsked = new Promise<void>(resolve => asked = resolve)
    worker = await startStubWorker(() => {
      asked()
      return { actions: [['click', 0, 0], ['done']] }
    })
    const { deliver, guest } = fakeGuest([[1]])

    const pending = episode(guest, 1)
    await workerAsked
    expect(deliver).not.toHaveBeenCalled()
    open()
    const result = await pending

    expect(deliver).toHaveBeenCalledOnce()
    expect(result.steps[0]?.timing.save_wait_ms).toBeGreaterThanOrEqual(0)
  })

  it('discards the reply when its frame evidence cannot be written', async () => {
    worker = await startStubWorker(() => ({ actions: [['click', 0, 0]] }))
    const { deliver, guest } = fakeGuest([[1]])
    // Frames are written with `wx`: an existing file is never overwritten.
    await mkdir(join(directory, 'frames'))
    await writeFile(join(directory, 'frames', '0000.jpg'), '')

    const failure = await episode(guest, 1).catch((error: unknown) => error)

    expect(failure).toBeInstanceOf(EpisodeError)
    expect((failure as EpisodeError).cause).toMatchObject({ code: 'EEXIST' })
    expect(worker.steps).toHaveLength(1)
    expect(deliver).not.toHaveBeenCalled()
  })

  it('stops on a failed delivery and keeps its receipt', async () => {
    worker = await startStubWorker(() => ({ actions: [['double', 5, 10], ['done']] }))
    const { deliver, guest } = fakeGuest([[1]], () => 'Missing or unsuccessful input delivery receipt')

    const failure = await episode(guest, 2).catch((error: unknown) => error)

    expect(failure).toBeInstanceOf(EpisodeError)
    expect((failure as EpisodeError).partial.steps[0]?.inputReceipts).toEqual([
      { durationMs: 1, error: 'Missing or unsuccessful input delivery receipt', operation: 'double' },
    ])
    expect(deliver).toHaveBeenCalledOnce()
  })
})
