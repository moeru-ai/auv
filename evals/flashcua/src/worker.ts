import { Buffer } from 'node:buffer'

/** The worker reply. `actions` is unvalidated; see `parseActions`. */
export interface StepReply {
  actions: unknown
  ril: string
  timing: Record<string, number>
}

/** One model step, as FlashCUA `live/osworld/serve.mjs` reads it. */
export interface StepRequest {
  /** Milliseconds since the previous step's last input; 0 on the first step. */
  elapsedMs: number
  instruction: string
  /** One worker session per episode. */
  session: string
  step: number
}

// NOTICE: the binary step body of FlashCUA `live/osworld/serve.mjs` at the
// pinned commit: one UTF-8 JSON line, LF, then the raw JPEG. JSON escapes line
// breaks inside strings, so the first LF always ends the metadata.
export const BINARY_STEP_TYPE = 'application/x-flashcua-jpeg'

// One step includes GUI-Owl inference (about 615 ms on an RTX 3090); a stuck
// worker must still fail the episode rather than hang it.
const STEP_TIMEOUT_MS = 60_000

/**
 * Posts one frame to the worker and returns its reply. The JPEG is streamed
 * after the metadata line instead of being concatenated or base64-encoded.
 */
export async function postStep(worker: URL, jpeg: Uint8Array, request: StepRequest, signal: AbortSignal): Promise<StepReply> {
  const metadata = {
    elapsed_ms: request.elapsedMs,
    instruction: request.instruction,
    session: request.session,
    step: request.step,
  }
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(Buffer.from(`${JSON.stringify(metadata)}\n`))
      controller.enqueue(jpeg)
      controller.close()
    },
  })
  const response = await fetch(new URL('/step', worker), {
    body,
    // NOTICE: a stream body requires `duplex: 'half'`
    // (https://fetch.spec.whatwg.org/#dom-requestinit-duplex); the DOM
    // `RequestInit` type in TypeScript lacks the member.
    duplex: 'half',
    headers: { 'Content-Type': BINARY_STEP_TYPE },
    method: 'POST',
    signal: AbortSignal.any([signal, AbortSignal.timeout(STEP_TIMEOUT_MS)]),
  } as RequestInit)
  if (!response.ok)
    throw new Error(`FlashCUA worker HTTP ${response.status}: ${(await response.text()).slice(0, 300)}`)
  const reply = await response.json() as null | Partial<StepReply>
  if (typeof reply !== 'object' || reply === null || typeof reply.ril !== 'string' || typeof reply.timing !== 'object' || reply.timing === null)
    throw new Error('FlashCUA worker reply lacks ril or timing')
  return { actions: reply.actions, ril: reply.ril, timing: reply.timing }
}
