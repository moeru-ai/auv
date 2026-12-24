import type { AuvConnection, InputActionProgress, RunnerClient } from '@auv-js/sdk/node'

import type { InputAction, ScreenRect } from './actions'

import { CaptureSource, createAuv, ImageEncoding, inputActionProgress, InputDeliveryPath, InputPolicy, MouseButton, StreamFallbackCause } from '@auv-js/sdk/node'

import { screenPoint } from './actions'

/** The exact JPEG the model gets, and the screen bounds its pixels cover. */
export interface Frame {
  bounds: ScreenRect
  evidence: FrameEvidence
  jpeg: Uint8Array
  timing: { display_ms: number, fetch_ms: number }
}

/** Where a frame came from, recorded per step. */
export interface FrameEvidence {
  arrivalTimeNs?: string
  backend?: string
  bytes: number
  captureId: string
  height: number
  source: 'one-shot' | 'stream'
  sourceSequence?: string
  streamFallback?: { cause: string, detail: string }
  streamId?: string
  width: number
}

export interface Guest {
  /** Releases the stream lease, then closes the connection. */
  close: () => Promise<void>
  /** Delivers one action against the bounds of the frame the model saw. Never throws for a failed delivery; see `InputReceipt.error`. */
  deliver: (action: InputAction, bounds: ScreenRect, signal: AbortSignal) => Promise<InputReceipt>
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

  return {
    close,
    async deliver(action, bounds, callSignal) {
      const start = performance.now()
      try {
        const result = await send(runner.input, action, bounds, callSignal)
        return { action: result, durationMs: performance.now() - start, error: deliveryError(result), operation: action[0] }
      }
      catch (cause) {
        return { durationMs: performance.now() - start, error: String(cause), operation: action[0], progress: inputActionProgress(cause) }
      }
    },
    async read(callSignal) {
      const start = performance.now()
      const { capture } = await runner.displays.capture(undefined, { maxStreamFrameAge: options.maxStreamFrameAge, signal: callSignal })
      const captured = performance.now()
      if (!capture?.ref?.captureId)
        throw new Error('The display capture omitted its reference')
      const { bounds } = capture
      if (!bounds || !(bounds.width > 0) || !(bounds.height > 0))
        throw new Error('The display capture omitted its screen bounds')
      const streamed = capture.source === CaptureSource.STREAM
      // Check before fetching pixels: another stream means another target.
      if (lease && streamed && capture.stream?.streamId !== lease.streamId)
        throw new Error('The display capture came from a different stream')
      const image = await runner.captures.image(capture, { encoding: ImageEncoding.JPEG, maxSize: options.maxSize, signal: callSignal })
      if (image.encoding !== ImageEncoding.JPEG || image.data.length === 0 || !image.width || !image.height)
        throw new Error('GetCaptureImage returned no JPEG')
      return {
        bounds: { height: bounds.height, width: bounds.width, x: bounds.x, y: bounds.y },
        evidence: {
          backend: capture.backend || undefined,
          bytes: image.data.length,
          captureId: capture.ref.captureId,
          height: image.height,
          source: streamed ? 'stream' : 'one-shot',
          width: image.width,
          ...(streamed && {
            arrivalTimeNs: capture.frameTime?.arrivalTimeNs.toString(),
            sourceSequence: capture.frameTime?.sourceSequence.toString(),
            streamId: capture.stream?.streamId,
          }),
          ...(capture.streamFallback && {
            streamFallback: { cause: StreamFallbackCause[capture.streamFallback.cause] ?? String(capture.streamFallback.cause), detail: capture.streamFallback.detail },
          }),
        },
        jpeg: image.data,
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

async function send(input: RunnerClient['input'], action: InputAction, bounds: ScreenRect, signal: AbortSignal): Promise<InputActionResult | undefined> {
  // Keys and text go to the focused application. Screen clicks carry no
  // policy: a window-targeted policy on a screen point fails on Wayland.
  const policy = InputPolicy.FOREGROUND_PREFERRED
  switch (action[0]) {
    case 'click':
    case 'double':
      return (await input.click(screenPoint(action[1], action[2], bounds), {
        button: MouseButton.LEFT,
        click: { count: action[0] === 'double' ? 2 : 1 },
      }, { signal })).action
    case 'keys':
      return (await input.pressKeys({
        options: { keys: action.slice(1).map(key => key.toLowerCase() === 'enter' ? 'return' : key.toLowerCase()) },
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
        start: { source: { case: 'point', value: screenPoint(action[1], action[2], bounds) } },
      }, { signal })
      for await (const { event } of stream) {
        if (event.case === 'completed')
          return event.value.action
      }
      throw new Error('MoveMouse ended without completion evidence')
    }
    case 'type':
      return (await input.typeText(action[1], { policy }, { signal })).action
  }
}
