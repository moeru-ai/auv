import type { FrameEvidence, Guest, InputReceipt } from './guest'

import { Buffer } from 'node:buffer'
import { randomUUID } from 'node:crypto'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

import { parseActions } from './actions'
import { postStep } from './worker'

export interface EpisodeOptions {
  /** An existing directory; frames go to `frames/` inside it. */
  directory: string
  // An episode only reads frames and delivers actions.
  guest: Pick<Guest, 'deliver' | 'read'>
  instruction: string
  maxSteps: number
  signal: AbortSignal
  /** How long a model `wait` action pauses before the next frame. */
  waitMs: number
  /** Base URL of the FlashCUA worker adapter (`live/osworld/serve.mjs`). */
  worker: URL
}

export interface EpisodeResult {
  /** `DONE` or `FAIL` when the model ended the episode. Neither verifies the task. */
  lastAction?: 'DONE' | 'FAIL'
  steps: StepRecord[]
}

/** One model step: the frame it saw, its reply, the input receipts and the stage timings. */
export interface StepRecord {
  /** The reply's `actions`, as JSON. */
  actions: string
  frame: FrameEvidence & { file: string }
  inputReceipts: InputReceipt[]
  ril?: string
  /** Why the episode stopped at this step without a model decision. */
  stopped?: string
  /**
   * Milliseconds. The loop cost is `display_ms + fetch_ms + request_ms +
   * save_wait_ms + execute_ms`; `save_ms` overlaps `request_ms`, so adding it
   * too would count the write twice. Worker fields such as `infer_ms` are
   * part of `request_ms`.
   */
  timing: Record<string, number>
}

/** An episode failure that keeps the steps taken before it for review. */
export class EpisodeError extends Error {
  constructor(readonly partial: EpisodeResult, cause: unknown) {
    super(`Episode stopped after ${String(partial.steps.length)} steps`, { cause })
    this.name = 'EpisodeError'
  }
}

// Capture IDs change on every read, so a loop is detected on the delivered
// bytes. The Runner encodes identical pixels to identical JPEG bytes; a
// re-encode that differs only lets the loop run longer, never stop early.
const REPEATS_BEFORE_STOP = 3

/**
 * Runs one FlashCUA session against one guest. Each step reads a frame,
 * starts writing it as evidence and asks the worker in parallel, and delivers
 * input only after both finished: no guest input may precede the evidence of
 * the frame it was decided on.
 */
export async function runEpisode(options: EpisodeOptions): Promise<EpisodeResult> {
  const { directory, guest, instruction, signal } = options
  const session = randomUUID()
  const result: EpisodeResult = { steps: [] }
  let completed: number | undefined
  let previous: undefined | { actions: string, jpeg: Uint8Array }
  let repeats = 0
  try {
    await mkdir(join(directory, 'frames'), { mode: 0o700, recursive: true })
    for (let step = 0; step < options.maxSteps; step++) {
      const frame = await guest.read(signal)
      const file = join('frames', `${String(step).padStart(4, '0')}.jpg`)
      const requestStart = performance.now()
      const save = (async () => {
        await writeFile(join(directory, file), frame.jpeg, { flag: 'wx', mode: 0o600 })
        return performance.now() - requestStart
      })()
      const predict = (async () => {
        const reply = await postStep(options.worker, frame.jpeg, {
          elapsedMs: completed === undefined ? 0 : Math.round(requestStart - completed),
          instruction,
          session,
          step,
        }, signal)
        return { received: performance.now(), reply }
      })()
      // Drain both before acting, even on failure, so only this frame is in flight.
      const [saved, predicted] = await Promise.allSettled([save, predict])
      if (saved.status === 'rejected' && predicted.status === 'rejected')
        throw new AggregateError([saved.reason, predicted.reason], 'Frame save and prediction failed')
      if (saved.status === 'rejected')
        throw saved.reason
      if (predicted.status === 'rejected')
        throw predicted.reason
      signal.throwIfAborted()

      const { received, reply } = predicted.value
      const executeStart = performance.now()
      const record: StepRecord = {
        actions: JSON.stringify(reply.actions),
        frame: { ...frame.evidence, file },
        inputReceipts: [],
        ril: reply.ril,
        timing: {},
      }
      result.steps.push(record)
      try {
        const actions = parseActions(reply.actions)
        if (!actions) {
          record.stopped = 'Rejected an invalid or unsupported action batch'
          return result
        }
        const unchanged = previous?.actions === record.actions && Buffer.from(frame.jpeg).equals(previous.jpeg)
        repeats = unchanged ? repeats + 1 : 1
        if (repeats >= REPEATS_BEFORE_STOP && actions.some(action => action[0] !== 'wait')) {
          record.stopped = 'Stopped repeated actions on an unchanged frame'
          return result
        }
        previous = { actions: record.actions, jpeg: frame.jpeg }
        for (const action of actions) {
          switch (action[0]) {
            case 'done':
            case 'fail':
              result.lastAction = action[0] === 'done' ? 'DONE' : 'FAIL'
              return result
            case 'wait':
              await sleep(options.waitMs, undefined, { signal })
              break
            default: {
              const receipt = await guest.deliver(action, frame.bounds, signal)
              record.inputReceipts.push(receipt)
              // Never replay an uncertain delivery: stop the episode instead.
              if (receipt.error)
                throw new Error(`${action[0]} delivery failed: ${receipt.error}`)
            }
          }
          completed = performance.now()
        }
      }
      finally {
        record.timing = {
          ...reply.timing,
          ...frame.timing,
          execute_ms: performance.now() - executeStart,
          request_ms: received - requestStart,
          save_ms: saved.value,
          save_wait_ms: executeStart - received,
        }
      }
    }
    return result
  }
  catch (error) {
    throw new EpisodeError(result, error)
  }
}
