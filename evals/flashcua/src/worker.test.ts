import type { StubWorker } from './testing/stub-worker'

import { afterEach, expect, it } from 'vitest'

import { startStubWorker } from './testing/stub-worker'
import { postStep } from './worker'

let worker: StubWorker | undefined
afterEach(async () => {
  await worker?.close()
  worker = undefined
})

const jpeg = new Uint8Array([0xFF, 0xD8, 10, 0, 0xFF, 0xD9])
const signal = new AbortController().signal

it('streams the metadata line then the raw JPEG, with line breaks escaped in the instruction', async () => {
  worker = await startStubWorker(() => ({ actions: [['click', 1, 2]], ril: 'click', timing: { infer_ms: 12 } }))
  const reply = await postStep(worker.url, jpeg, { elapsedMs: 17, instruction: '测试\nopen', session: 's-1', step: 3 }, signal)

  expect(worker.steps[0]?.metadata).toEqual({ elapsed_ms: 17, instruction: '测试\nopen', session: 's-1', step: 3 })
  // The JPEG holds an LF byte; only the first LF ends the metadata.
  expect([...worker.steps[0]!.jpeg]).toEqual([...jpeg])
  expect(reply).toEqual({ actions: [['click', 1, 2]], ril: 'click', timing: { infer_ms: 12 } })
})

it('reports a worker error with its body', async () => {
  worker = await startStubWorker(() => {
    throw new Error('out of order, ended or mismatched task')
  })
  await expect(postStep(worker.url, jpeg, { elapsedMs: 0, instruction: 'x', session: 's', step: 0 }, signal))
    .rejects
    .toThrow(/HTTP 500: Error: out of order/)
})

it('rejects a reply without timing', async () => {
  worker = await startStubWorker(() => ({ timing: null }))
  await expect(postStep(worker.url, jpeg, { elapsedMs: 0, instruction: 'x', session: 's', step: 0 }, signal))
    .rejects
    .toThrow('lacks ril or timing')
})
