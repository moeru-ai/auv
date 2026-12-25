import type { AuvConnection, CaptureImage, InputActionProgress, RunnerClient } from '@auv-js/sdk/node'

import type { InputAction, ScreenRect } from './actions'

import { CaptureSource, createAuv, ImageEncoding, inputActionProgress, InputDeliveryPath, InputPolicy, MouseButton, StreamFallbackCause } from '@auv-js/sdk/node'

import { screenPoint } from './actions'

/** Where a capture's pixels came from. */
export interface CaptureEvidence {
  arrivalTimeNs?: string
  backend?: string
  captureId: string
  source: 'one-shot' | 'stream'
  sourceSequence?: string
  streamFallback?: { cause: string, detail: string }
  streamId?: string
}

/**
 * A primary display capture the Runner holds: its reference and metadata,
 * never its pixels. Fetch pixels with `Guest.image` on `evidence.captureId`.
 */
export interface DisplayCapture {
  bounds: ScreenRect
  evidence: CaptureEvidence
  /** Physical pixel size of the stored capture. */
  pixelSize?: { height: number, width: number }
  scaleFactor: number
  /** ThumbHash of the whole capture (about 20 bytes); empty when the Runner sent none. */
  thumbhash: Uint8Array
}

/** The exact JPEG the model gets, and the screen bounds its pixels cover. */
export interface Frame {
  bounds: ScreenRect
  evidence: FrameEvidence
  jpeg: Uint8Array
  timing: { display_ms: number, fetch_ms: number }
}

/** Where a frame came from and the JPEG the model got, recorded per step. */
export interface FrameEvidence extends CaptureEvidence {
  bytes: number
  height: number
  width: number
}

export interface Guest {
  /** Captures the primary display without fetching pixels. */
  capture: (signal: AbortSignal) => Promise<DisplayCapture>
  /** Releases the stream lease, then closes the connection. */
  close: () => Promise<void>
  /** Delivers one FlashCUA action against the bounds of the frame the model saw. Never throws for a failed delivery; see `InputReceipt.error`. */
  deliver: (action: InputAction, bounds: ScreenRect, signal: AbortSignal) => Promise<InputReceipt>
  /** Fetches the pixels of a capture this Runner holds. */
  image: (captureId: string, options: { encoding: ImageEncoding, maxSize?: { height: number, width: number } }, signal: AbortSignal) => Promise<CaptureImage>
  /** Delivers one input in logical screen space. Never throws for a failed delivery; see `InputReceipt.error`. */
  input: (input: ScreenInput, signal: AbortSignal) => Promise<InputReceipt>
  /** Captures the primary display and fetches its JPEG within `GuestOptions.maxSize`. */
  read: (signal: AbortSignal) => Promise<Frame>
}

export interface GuestOptions {
  /** Present for a paired Device; absent for the local daemon's own Device. */
  deviceId?: string
  /**
   * Hold a primary display capture stream lease for the episode, so display
   * captures answer from the stream's newest frame. Opening fails on a
   * Runner without a display stream backend.
   */
  displayStream: boolean
  /** Fit fetched JPEGs inside this size; absence keeps the native pixels. */
  maxSize?: { height: number, width: number }
  /** Oldest stream frame a capture accepts, in milliseconds; absence takes the Runner default. */
  maxStreamFrameAge?: number
}

/**
 * Delivery evidence of one input call. `error` is set unless the typed
 * `InputActionResult` shows a successful attempt on its selected path. A
 * delivered action does not verify the task.
 */
export interface InputReceipt {
  action?: InputActionResult
  durationMs: number
  error?: string
  operation: InputAction[0]
  progress?: InputActionProgress
}

/**
 * One input in logical screen space, as `CapturedFrame.bounds`. Keys are AUV
 * key names, delivered as one combination to the focused application.
 */
export type ScreenInput
  = | { count: 1 | 2, kind: 'click', x: number, y: number }
    | { keys: string[], kind: 'keys' }
    | { kind: 'move', x: number, y: number }
    | { kind: 'type', text: string }

type InputActionResult = NonNullable<Awaited<ReturnType<RunnerClient['input']['click']>>['action']>

// Releasing a lease must still work after the episode signal aborted. The
// Runner expires the lease by itself after its idle timeout otherwise.
const LEASE_RELEASE_TIMEOUT_MS = 3000

/**
 * One persistent Runner route per episode for frames and input. The guest
 * takes over `connection`: `close` closes it, and so does a failed open.
 */
export async function openGuest(connection: AuvConnection, options: GuestOptions, signal: AbortSignal): Promise<Guest> {
  const runner = createAuv(connection).runner({ deviceId: options.deviceId, runnerClass: 'auv.core.local' })
  let lease: undefined | { leaseId: string, streamId: string }

  async function close() {
    try {
      if (lease)
        await runner.captureStreams.close({ lease: { leaseId: lease.leaseId } }, { signal: AbortSignal.timeout(LEASE_RELEASE_TIMEOUT_MS) })
    }
    catch (error) {
      // Keep the episode's own failure as the reported one.
      console.warn('Could not release the display stream lease', error)
    }
    finally {
      await connection.close()
    }
  }

  if (options.displayStream) {
    try {
      const opened = await runner.captureStreams.open({ target: { target: { case: 'display', value: {} } } }, { signal })
      if (opened.lease?.leaseId)
        lease = { leaseId: opened.lease.leaseId, streamId: opened.stream?.streamId ?? '' }
      if (!lease?.streamId)
        throw new Error('The display stream omitted its lease or stream ID')
    }
    catch (error) {
      await close()
      throw error
    }
  }

  async function capture(callSignal: AbortSignal): Promise<DisplayCapture> {
    const { capture } = await runner.displays.capture(undefined, { maxStreamFrameAge: options.maxStreamFrameAge, signal: callSignal })
    if (!capture?.ref?.captureId)
      throw new Error('The display capture omitted its reference')
    const { bounds } = capture
    if (!bounds || !(bounds.width > 0) || !(bounds.height > 0))
      throw new Error('The display capture omitted its screen bounds')
    const streamed = capture.source === CaptureSource.STREAM
    // Check before anyone fetches pixels: another stream means another target.
    if (lease && streamed && capture.stream?.streamId !== lease.streamId)
      throw new Error('The display capture came from a different stream')
    return {
      bounds: { height: bounds.height, width: bounds.width, x: bounds.x, y: bounds.y },
      evidence: {
        backend: capture.backend || undefined,
        captureId: capture.ref.captureId,
        source: streamed ? 'stream' : 'one-shot',
        ...(streamed && {
          arrivalTimeNs: capture.frameTime?.arrivalTimeNs.toString(),
          sourceSequence: capture.frameTime?.sourceSequence.toString(),
          streamId: capture.stream?.streamId,
        }),
        ...(capture.streamFallback && {
          streamFallback: { cause: StreamFallbackCause[capture.streamFallback.cause] ?? String(capture.streamFallback.cause), detail: capture.streamFallback.detail },
        }),
      },
      pixelSize: capture.pixelSize && { height: capture.pixelSize.height, width: capture.pixelSize.width },
      scaleFactor: capture.scaleFactor,
      thumbhash: capture.thumbhash,
    }
  }

  async function input(screenInput: ScreenInput, callSignal: AbortSignal): Promise<InputReceipt> {
    const operation = screenInput.kind === 'click' && screenInput.count === 2 ? 'double' : screenInput.kind
    const start = performance.now()
    try {
      const result = await send(runner.input, screenInput, callSignal)
      return { action: result, durationMs: performance.now() - start, error: deliveryError(result), operation }
    }
    catch (cause) {
      return { durationMs: performance.now() - start, error: String(cause), operation, progress: inputActionProgress(cause) }
    }
  }

  const image: Guest['image'] = (captureId, { encoding, maxSize }, callSignal) =>
    runner.captures.image(captureId, { encoding, maxSize, signal: callSignal })

  return {
    capture,
    close,
    deliver: (action, bounds, callSignal) => input(screenInput(action, bounds), callSignal),
    image,
    input,
    async read(callSignal) {
      const start = performance.now()
      const { bounds, evidence } = await capture(callSignal)
      const captured = performance.now()
      const jpeg = await image(evidence.captureId, { encoding: ImageEncoding.JPEG, maxSize: options.maxSize }, callSignal)
      if (jpeg.encoding !== ImageEncoding.JPEG || jpeg.data.length === 0 || !jpeg.width || !jpeg.height)
        throw new Error('GetCaptureImage returned no JPEG')
      return {
        bounds,
        evidence: { ...evidence, bytes: jpeg.data.length, height: jpeg.height, width: jpeg.width },
        jpeg: jpeg.data,
        timing: { display_ms: captured - start, fetch_ms: performance.now() - captured },
      }
    },
  }
}

/** Why `result` is not a successful delivery, or `undefined` when it is. */
function deliveryError(result: InputActionResult | undefined): string | undefined {
  const last = result?.attempts.at(-1)
  const path = result?.selectedPath
  const delivered = last?.succeeded === true && last.path === path
    && path !== InputDeliveryPath.UNSPECIFIED && path !== InputDeliveryPath.NOOP && path !== InputDeliveryPath.UNSUPPORTED
    && Object.values(InputDeliveryPath).includes(path)
  return delivered ? undefined : 'Missing or unsuccessful input delivery receipt'
}

/** Maps a FlashCUA action onto the screen bounds of the frame the model saw. */
function screenInput(action: InputAction, bounds: ScreenRect): ScreenInput {
  switch (action[0]) {
    case 'click':
    case 'double':
      return { count: action[0] === 'double' ? 2 : 1, kind: 'click', ...screenPoint(action[1], action[2], bounds) }
    case 'keys':
      // FlashCUA names the return key `enter`; AUV key names are lower case.
      return { keys: action.slice(1).map(key => key.toLowerCase() === 'enter' ? 'return' : key.toLowerCase()), kind: 'keys' }
    case 'move':
      return { kind: 'move', ...screenPoint(action[1], action[2], bounds) }
    case 'type':
      return { kind: 'type', text: action[1] }
  }
}

async function send(input: RunnerClient['input'], screenInput: ScreenInput, signal: AbortSignal): Promise<InputActionResult | undefined> {
  // Keys and text go to the focused application. Screen clicks carry no
  // policy: a window-targeted policy on a screen point fails on Wayland.
  const policy = InputPolicy.FOREGROUND_PREFERRED
  switch (screenInput.kind) {
    case 'click':
      return (await input.click({ x: screenInput.x, y: screenInput.y }, {
        button: MouseButton.LEFT,
        click: { count: screenInput.count },
      }, { signal })).action
    case 'keys':
      return (await input.pressKeys({
        options: { keys: screenInput.keys },
        policy,
        target: { recipient: { case: 'foreground', value: true } },
      }, { signal })).action
    case 'move': {
      // TODO(input-move-to): the SDK has no direct pointer move. This mirrors
      // Rust `MoveMouseRequest::direct`: an empty curve delivers only the
      // start point. Replace it when a typed move-to lands.
      const stream = await input.moveMouse({
        curve: { start: { x: 0, y: 0 } },
        mapping: { height: 1, width: 1 },
        options: {},
        start: { source: { case: 'point', value: { x: screenInput.x, y: screenInput.y } } },
      }, { signal })
      for await (const { event } of stream) {
        if (event.case === 'completed')
          return event.value.action
      }
      throw new Error('MoveMouse ended without completion evidence')
    }
    case 'type':
      return (await input.typeText(screenInput.text, { policy }, { signal })).action
  }
}
