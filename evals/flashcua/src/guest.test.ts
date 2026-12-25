import type { MockRouter, MockService, Transport } from '@auv-js/sdk/node'

import { CaptureService, CaptureSource, CaptureStreamService, connect, createMockTransport, DisplayService, ImageEncoding, InputDeliveryPath, InputPolicy, InputService, StreamFallbackCause } from '@auv-js/sdk/node'
import { describe, expect, it, vi } from 'vitest'

import { openGuest } from './guest'

type MoveEvent = ReturnType<MoveMouse> extends AsyncIterable<infer Event> ? Event : never
type MoveMouse = NonNullable<MockService<typeof InputService>['moveMouse']>

const bounds = { height: 1080, width: 1920, x: 0, y: 0 }
const jpeg = { data: new Uint8Array([0xFF, 0xD8, 1]), encoding: ImageEncoding.JPEG, height: 800, width: 1280 }
const path = InputDeliveryPath.FOREGROUND_SYSTEM_EVENTS
const delivered = { attempts: [{ path, succeeded: true }], selectedPath: path }
const started: MoveEvent = { event: { case: 'started', value: {} } }
const completed: MoveEvent = { event: { case: 'completed', value: { action: { attempts: [{ path: InputDeliveryPath.FOREGROUND_SYSTEM_EVENTS, succeeded: true }], selectedPath: InputDeliveryPath.FOREGROUND_SYSTEM_EVENTS } } } }
const options = { deviceId: 'guest', displayStream: false, maxSize: { height: 800, width: 1280 } }

// A mock Runner behind the SDK's own client, so routing, request encoding and
// Duration conversion are the real ones.
async function runner(define: (router: MockRouter) => void) {
  const transport = createMockTransport(define)
  const close = vi.fn<Transport['close']>((...args) => transport.close(...args))
  const connection = await connect({ transport: { ...transport, close } })
  return { close, connection }
}

describe('openGuest frames', () => {
  it('leases the primary display, records stream and one-shot frames, and releases the lease after an abort', async () => {
    const calls: string[] = []
    const devices = new Set<null | string>()
    const { close, connection } = await runner(({ service }) => {
      service(CaptureStreamService, {
        closeCaptureStream: (request, call) => {
          calls.push(`close ${request.lease?.leaseId}`)
          expect(call.signal?.aborted).toBe(false)
          return {}
        },
        openCaptureStream: (request, call) => {
          calls.push(`open ${request.target?.target.case}`)
          devices.add(call.headers.get('auv-device-id'))
          return { lease: { leaseId: 'lease-1' }, stream: { streamId: 'display-1' } }
        },
      })
      service(DisplayService, {
        captureDisplay: (request) => {
          calls.push(`capture ${String(request.maxStreamFrameAge?.nanos)}`)
          return calls.length === 2
            ? { capture: { bounds, frameTime: { arrivalTimeNs: 9_007_199_254_740_993n, sourceSequence: 7n }, ref: { captureId: 'one' }, source: CaptureSource.STREAM, stream: { streamId: 'display-1' } } }
            : { capture: { backend: 'wayland.wlr-screencopy', bounds, ref: { captureId: 'two' }, source: CaptureSource.ONE_SHOT, streamFallback: { cause: StreamFallbackCause.STALE_FRAME, detail: '140 ms old' } } }
        },
      })
      service(CaptureService, {
        getCaptureImage: (request) => {
          calls.push(`image ${request.capture?.captureId} ${request.maxSize?.width}x${request.maxSize?.height} ${ImageEncoding[request.encoding]}`)
          return { image: jpeg }
        },
      })
    })
    const episode = new AbortController()
    const guest = await openGuest(connection, { ...options, displayStream: true, maxStreamFrameAge: 50 }, episode.signal)

    const streamed = await guest.read(episode.signal)
    const fallback = await guest.read(episode.signal)
    episode.abort()
    await guest.close()

    expect(streamed.evidence).toEqual({
      arrivalTimeNs: '9007199254740993',
      bytes: 3,
      captureId: 'one',
      height: 800,
      source: 'stream',
      sourceSequence: '7',
      streamId: 'display-1',
      width: 1280,
    })
    expect(streamed.bounds).toEqual(bounds)
    expect([...streamed.jpeg]).toEqual([...jpeg.data])
    expect(fallback.evidence).toEqual({
      backend: 'wayland.wlr-screencopy',
      bytes: 3,
      captureId: 'two',
      height: 800,
      source: 'one-shot',
      streamFallback: { cause: 'STALE_FRAME', detail: '140 ms old' },
      width: 1280,
    })
    expect(calls).toEqual([
      'open display',
      'capture 50000000',
      'image one 1280x800 JPEG',
      'capture 50000000',
      'image two 1280x800 JPEG',
      'close lease-1',
    ])
    expect([...devices]).toEqual(['guest'])
    expect(close).toHaveBeenCalledOnce()
  })

  it('rejects a frame from another stream before fetching its pixels', async () => {
    const getCaptureImage = vi.fn(() => ({ image: jpeg }))
    const { connection } = await runner(({ service }) => {
      service(CaptureStreamService, {
        closeCaptureStream: () => ({}),
        openCaptureStream: () => ({ lease: { leaseId: 'lease-1' }, stream: { streamId: 'display-1' } }),
      })
      service(DisplayService, { captureDisplay: () => ({ capture: { bounds, ref: { captureId: 'x' }, source: CaptureSource.STREAM, stream: { streamId: 'other' } } }) })
      service(CaptureService, { getCaptureImage })
    })
    const signal = new AbortController().signal
    const guest = await openGuest(connection, { ...options, displayStream: true }, signal)

    await expect(guest.read(signal)).rejects.toThrow('different stream')
    expect(getCaptureImage).not.toHaveBeenCalled()
    await guest.close()
  })

  it('releases the lease and closes the connection when the stream reference is incomplete', async () => {
    const closeCaptureStream = vi.fn(() => ({}))
    const { close, connection } = await runner(({ service }) => {
      service(CaptureStreamService, { closeCaptureStream, openCaptureStream: () => ({ lease: { leaseId: 'lease-1' } }) })
    })

    await expect(openGuest(connection, { ...options, displayStream: true }, new AbortController().signal)).rejects.toThrow('omitted its lease or stream ID')
    expect(closeCaptureStream).toHaveBeenCalledOnce()
    expect(close).toHaveBeenCalledOnce()
  })

  it('opens no lease by default and rejects a capture without screen bounds', async () => {
    const { connection } = await runner(({ service }) => {
      service(DisplayService, { captureDisplay: () => ({ capture: { ref: { captureId: 'x' } } }) })
    })
    const signal = new AbortController().signal
    const guest = await openGuest(connection, options, signal)

    await expect(guest.read(signal)).rejects.toThrow('omitted its screen bounds')
    await guest.close()
  })
})

describe('openGuest input', () => {
  it('delivers each action as one typed call against the frame bounds', async () => {
    const requests: Record<string, unknown>[] = []
    const { connection } = await runner(({ service }) => {
      service(InputService, {
        clickPoint: (request) => {
          requests.push({ click: request.options?.click?.count, policy: request.options?.policy, position: { x: request.position?.x, y: request.position?.y } })
          return { action: delivered }
        },
        moveMouse: async function* (request) {
          const source = request.start?.source
          requests.push({ move: source?.case === 'point' ? { x: source.value.x, y: source.value.y } : source?.case, segments: request.curve?.segments.length })
          yield started
          yield completed
        } satisfies MoveMouse,
        pressKeys: (request) => {
          requests.push({ keys: request.options?.keys, policy: request.policy, recipient: request.target?.recipient })
          return { action: delivered }
        },
        typeText: (request) => {
          requests.push({ policy: request.options?.policy, text: request.text })
          return { action: delivered }
        },
      })
    })
    const signal = new AbortController().signal
    const guest = await openGuest(connection, options, signal)
    const frame = { height: 600, width: 900, x: 100, y: 50 }

    const receipts = [
      await guest.deliver(['double', 500, 500], frame, signal),
      await guest.deliver(['click', 200, 400], frame, signal),
      await guest.deliver(['move', 1000, 0], frame, signal),
      await guest.deliver(['keys', 'Ctrl', 'Enter'], frame, signal),
      await guest.deliver(['type', '文字'], frame, signal),
    ]

    expect(receipts.map(receipt => [receipt.operation, receipt.error])).toEqual([
      ['double', undefined],
      ['click', undefined],
      ['move', undefined],
      ['keys', undefined],
      ['type', undefined],
    ])
    expect(receipts[0]?.action).toMatchObject({ selectedPath: path })
    expect(requests).toEqual([
      // A double click is one click of count 2, never two single clicks.
      { click: 2, policy: InputPolicy.UNSPECIFIED, position: { x: 550, y: 350 } },
      { click: 1, policy: InputPolicy.UNSPECIFIED, position: { x: 280, y: 290 } },
      { move: { x: 999, y: 50 }, segments: 0 },
      { keys: ['ctrl', 'return'], policy: InputPolicy.FOREGROUND_PREFERRED, recipient: { case: 'foreground', value: true } },
      { policy: InputPolicy.FOREGROUND_PREFERRED, text: '文字' },
    ])
    await guest.close()
  })

  it.each([
    ['no action result', {}],
    ['a failed last attempt', { action: { ...delivered, attempts: [{ path, succeeded: false }] } }],
    ['a no-op path', { action: { attempts: [{ path: InputDeliveryPath.NOOP, succeeded: true }], selectedPath: InputDeliveryPath.NOOP } }],
  ])('marks %s as a failed delivery', async (_, response) => {
    const { connection } = await runner(({ service }) => {
      service(InputService, { clickPoint: () => response })
    })
    const signal = new AbortController().signal
    const guest = await openGuest(connection, options, signal)

    const receipt = await guest.deliver(['click', 0, 0], bounds, signal)
    expect(receipt.error).toBe('Missing or unsuccessful input delivery receipt')
    await guest.close()
  })

  it('turns a truncated move stream and an RPC error into failed receipts', async () => {
    const { connection } = await runner(({ service }) => {
      service(InputService, {
        moveMouse: async function* () {
          yield started
        } satisfies MoveMouse,
      })
    })
    const signal = new AbortController().signal
    const guest = await openGuest(connection, options, signal)

    expect((await guest.deliver(['move', 1, 2], bounds, signal)).error).toContain('without completion evidence')
    expect((await guest.deliver(['click', 1, 2], bounds, signal)).error).toContain('does not implement')
    await guest.close()
  })
})
