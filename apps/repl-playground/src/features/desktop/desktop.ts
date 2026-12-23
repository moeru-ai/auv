import type { Backend } from '../../backend/types'

import { decodeThumbHash } from '../../preview'
import { decodeBitmap } from '../../runtime/rpc-resources'
import { actions, usePlayground } from '../../store'
import { useDeviceTarget } from '../device/device-target'

let capture: AbortController | undefined
let liveTimer: number | undefined

/** Reloads the accessibility tree from the active backend, when supported. */
export async function refreshAxTree(): Promise<void> {
  const backend = usePlayground.getState().backend
  if (!backend?.accessibilityTree) {
    usePlayground.setState({ axTree: null })
    return
  }
  const axTree = await backend.accessibilityTree()
  if (usePlayground.getState().backend === backend)
    usePlayground.setState({ axTree })
}

/** Polls display captures into the canvas while live mode is on. */
export function setLive(live: boolean): void {
  usePlayground.setState({ live })
  if (live)
    startCapture(usePlayground.getState().backend)
  else
    stopCapture()
}

/** Keeps the shared desktop view in sync with the selected Device backend. */
export function watchDevice(): () => void {
  const activate = (backend: Backend | null) => {
    const state = usePlayground.getState()
    if (backend !== state.backend) {
      for (const frame of Object.values(state.liveFrames)) {
        frame.bitmap?.close()
        frame.preview?.close()
      }
      usePlayground.setState({ axTree: null, backend, displays: [], live: false, liveFrames: {} })
    }
    startCapture(backend)
    void refreshAxTree().catch(() => {})
  }
  const unsubscribe = useDeviceTarget.subscribe(state => state.backend, activate)
  activate(useDeviceTarget.getState().backend)
  return () => {
    unsubscribe()
    stopCapture()
  }
}

async function captureDisplays(backend: Backend, signal: AbortSignal): Promise<void> {
  const displays = await backend.listDisplays()
  if (signal.aborted)
    return
  usePlayground.setState({ displays })
  const tick = async () => {
    for (const display of displays) {
      if (signal.aborted)
        return
      try {
        await captureLiveFrame(backend, display.id, signal)
      }
      catch (error) {
        if (!signal.aborted)
          console.warn(`Capture failed for display ${display.id}`, error)
      }
    }
    if (!signal.aborted && usePlayground.getState().live)
      liveTimer = window.setTimeout(() => void tick(), 900)
  }
  await tick()
}

/**
 * Captures a display for the canvas. A display with no pixels on screen yet
 * shows the capture's ThumbHash preview first, so a new connection paints at
 * once; later captures replace the previous pixels when they load.
 */
async function captureLiveFrame(backend: Backend, displayId: string, signal: AbortSignal): Promise<void> {
  const frame = await backend.captureDisplay(displayId, { logical: true, signal })
  if (signal.aborted)
    return
  const capturedAt = Date.now()
  const shown = usePlayground.getState().liveFrames[displayId]
  const preview = shown?.bitmap ? undefined : await decodeThumbHash(frame.thumbhash)
  if (signal.aborted) {
    preview?.close()
    return
  }
  if (preview)
    actions.setLiveFrame(displayId, { bounds: frame.bounds, capturedAt, preview })
  const bitmap = await decodeBitmap(backend, frame)
  if (signal.aborted) {
    bitmap.close()
    return
  }
  actions.setLiveFrame(displayId, { bitmap, bounds: frame.bounds, capturedAt, preview, revealedAt: preview ? performance.now() : undefined })
}

function startCapture(backend: Backend | null): void {
  stopCapture()
  if (!backend)
    return
  capture = new AbortController()
  const { signal } = capture
  void captureDisplays(backend, signal).catch((error) => {
    if (!signal.aborted)
      console.warn('Loading the desktop failed', error)
  })
}

function stopCapture(): void {
  capture?.abort()
  capture = undefined
  window.clearTimeout(liveTimer)
}
