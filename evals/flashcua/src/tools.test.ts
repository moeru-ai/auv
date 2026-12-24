import type { MockRouter, MockService } from '@auv-js/sdk/node'

import type { Tool } from './tools'

import { CaptureService, CaptureSource, CaptureStreamService, connect, createMockTransport, DisplayService, ImageEncoding, InputDeliveryPath, InputPolicy, InputService } from '@auv-js/sdk/node'
import { describe, expect, it, vi } from 'vitest'

import { openGuest } from './guest'
import { createTools } from './tools'

type MoveEvent = ReturnType<MoveMouse> extends AsyncIterable<infer Event> ? Event : never
type MoveMouse = NonNullable<MockService<typeof InputService>['moveMouse']>

const bounds = { height: 1080, width: 1920, x: 0, y: 0 }
const path = InputDeliveryPath.FOREGROUND_SYSTEM_EVENTS
const delivered = { attempts: [{ path, succeeded: true }], selectedPath: path }
const signal = new AbortController().signal

// The tools over a real guest, behind the SDK's own client and a mock Runner.
async function tools(define: (router: MockRouter) => void, displayStream = false) {
  const connection = await connect({ transport: createMockTransport(define) })
  const guest = await openGuest(connection, { deviceId: 'guest', displayStream }, signal)
  const list = createTools(guest)
  return {
    call: (name: string, args: unknown) => (list.find(tool => tool.name === name) as Tool).call(args, signal),
    close: () => guest.close(),
    list,
  }
}

describe('capture tools', () => {
  it('returns the capture reference, bounds, stream provenance and ThumbHash of a capture, but no pixels', async () => {
    const getCaptureImage = vi.fn(() => ({ image: { data: new Uint8Array([1]), encoding: ImageEncoding.JPEG, height: 1, width: 1 } }))
    const server = await tools(({ service }) => {
      service(CaptureStreamService, {
        closeCaptureStream: () => ({}),
        openCaptureStream: () => ({ lease: { leaseId: 'lease-1' }, stream: { streamId: 'display-1' } }),
      })
      service(DisplayService, {
        captureDisplay: () => ({
          capture: {
            backend: 'sck.display',
            bounds,
            frameTime: { arrivalTimeNs: 42n, sourceSequence: 7n },
            pixelSize: { height: 2160, width: 3840 },
            ref: { captureId: 'cap-1' },
            scaleFactor: 2,
            source: CaptureSource.STREAM,
            stream: { streamId: 'display-1' },
            thumbhash: new Uint8Array([0xAB, 0xCD]),
          },
        }),
      })
      service(CaptureService, { getCaptureImage })
    }, true)

    const result = await server.call('capture_display', {})

    expect(result.isError).toBeUndefined()
    expect(result.structuredContent).toEqual({
      arrivalTimeNs: '42',
      backend: 'sck.display',
      bounds,
      captureId: 'cap-1',
      pixelSize: { height: 2160, width: 3840 },
      scaleFactor: 2,
      source: 'stream',
      sourceSequence: '7',
      streamId: 'display-1',
      thumbhash: 'q80=',
    })
    expect(result.content).toEqual([{ text: JSON.stringify(result.structuredContent), type: 'text' }])
    expect(getCaptureImage).not.toHaveBeenCalled()
    await server.close()
  })

  it('fetches pixels only on request, by capture ID, as a bounded JPEG by default', async () => {
    const requests: string[] = []
    const server = await tools(({ service }) => {
      service(CaptureService, {
        getCaptureImage: (request) => {
          requests.push(`${request.capture?.captureId} ${request.maxSize?.width}x${request.maxSize?.height} ${ImageEncoding[request.encoding]}`)
          const encoding = request.encoding
          return { image: { data: new Uint8Array([0xFF, 0xD8, 0xFF]), encoding, height: 720, width: 1280 } }
        },
      })
    })

    const jpeg = await server.call('get_capture_image', { captureId: 'cap-1' })
    const png = await server.call('get_capture_image', { captureId: 'cap-1', format: 'png', maxHeight: 1080, maxWidth: 1920 })

    expect(jpeg.content[0]).toEqual({ data: '/9j/', mimeType: 'image/jpeg', type: 'image' })
    expect(jpeg.structuredContent).toEqual({ bytes: 3, captureId: 'cap-1', height: 720, mimeType: 'image/jpeg', width: 1280 })
    expect(png.content[0]).toMatchObject({ mimeType: 'image/png', type: 'image' })
    expect(requests).toEqual(['cap-1 1280x800 JPEG', 'cap-1 1920x1080 PNG'])
    await server.close()
  })

  it('rejects an unbounded or oversized pixel request before it reaches the Runner', async () => {
    const getCaptureImage = vi.fn(() => ({}))
    const server = await tools(({ service }) => {
      service(CaptureService, { getCaptureImage })
    })

    for (const args of [{ captureId: 'cap-1', maxWidth: 3840 }, { captureId: 'cap-1', maxHeight: 0 }, { captureId: '' }, { captureId: 'cap-1', format: 'rgba' }]) {
      const result = await server.call('get_capture_image', args)
      expect(result.isError).toBe(true)
      expect(result.content[0]).toMatchObject({ text: expect.stringContaining('Invalid arguments') })
    }
    expect(getCaptureImage).not.toHaveBeenCalled()
    await server.close()
  })

  it('reports an evicted capture as a tool error', async () => {
    const server = await tools(({ service }) => {
      service(CaptureService, { getCaptureImage: () => ({}) })
    })

    const result = await server.call('get_capture_image', { captureId: 'gone' })

    expect(result.isError).toBe(true)
    expect(result.content[0]).toMatchObject({ text: expect.stringContaining('omitted image') })
    await server.close()
  })
})

describe('input tools', () => {
  it('delivers each tool as one typed input call in logical screen space and returns its receipt', async () => {
    const requests: Record<string, unknown>[] = []
    const server = await tools(({ service }) => {
      service(InputService, {
        clickPoint: (request) => {
          requests.push({ click: request.options?.click?.count, policy: request.options?.policy, position: { x: request.position?.x, y: request.position?.y } })
          return { action: delivered }
        },
        moveMouse: async function* (request) {
          const source = request.start?.source
          requests.push({ move: source?.case === 'point' ? { x: source.value.x, y: source.value.y } : source?.case })
          yield { event: { case: 'completed', value: { action: delivered } } } satisfies MoveEvent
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

    const results = [
      await server.call('click', { count: 2, x: 640.5, y: 360 }),
      await server.call('click', { x: 10, y: 20 }),
      await server.call('move_mouse', { x: 5, y: 6 }),
      await server.call('press_keys', { keys: ['ctrl', 'a'] }),
      await server.call('type_text', { text: 'hello\nworld' }),
    ]

    expect(results.map(result => [result.isError, result.structuredContent?.operation])).toEqual([
      [undefined, 'double'],
      [undefined, 'click'],
      [undefined, 'move'],
      [undefined, 'keys'],
      [undefined, 'type'],
    ])
    expect(results[0]?.structuredContent).toMatchObject({
      attempts: [{ path: 'FOREGROUND_SYSTEM_EVENTS', succeeded: true }],
      delivered: true,
      selectedPath: 'FOREGROUND_SYSTEM_EVENTS',
      verified: false,
    })
    expect(requests).toEqual([
      // A double click is one click of count 2, never two single clicks.
      { click: 2, policy: InputPolicy.UNSPECIFIED, position: { x: 640.5, y: 360 } },
      { click: 1, policy: InputPolicy.UNSPECIFIED, position: { x: 10, y: 20 } },
      { move: { x: 5, y: 6 } },
      // MCP keys are AUV key names, passed through without FlashCUA renames.
      { keys: ['ctrl', 'a'], policy: InputPolicy.FOREGROUND_PREFERRED, recipient: { case: 'foreground', value: true } },
      { policy: InputPolicy.FOREGROUND_PREFERRED, text: 'hello\nworld' },
    ])
    await server.close()
  })

  it('marks an unsuccessful delivery receipt as a tool error and keeps the receipt', async () => {
    const server = await tools(({ service }) => {
      service(InputService, { clickPoint: () => ({ action: { ...delivered, attempts: [{ message: 'denied', path, succeeded: false }] } }) })
    })

    const result = await server.call('click', { x: 1, y: 2 })

    expect(result.isError).toBe(true)
    expect(result.structuredContent).toMatchObject({
      attempts: [{ message: 'denied', path: 'FOREGROUND_SYSTEM_EVENTS', succeeded: false }],
      delivered: false,
      error: 'Missing or unsuccessful input delivery receipt',
    })
    await server.close()
  })

  it('rejects invalid input arguments without calling the Runner', async () => {
    const clickPoint = vi.fn(() => ({ action: delivered }))
    const server = await tools(({ service }) => {
      service(InputService, { clickPoint })
    })

    for (const [name, args] of [['click', { x: 1 }], ['click', { count: 3, x: 1, y: 1 }], ['press_keys', { keys: [] }], ['press_keys', { keys: ['ctrl+a'] }], ['type_text', { text: '' }]] as const) {
      expect((await server.call(name, args)).isError).toBe(true)
    }
    expect(clickPoint).not.toHaveBeenCalled()
    await server.close()
  })

  it('lists one tool per probe operation with an object JSON Schema', async () => {
    const server = await tools(() => {})

    expect(server.list.map(tool => tool.name)).toEqual(['capture_display', 'get_capture_image', 'click', 'move_mouse', 'press_keys', 'type_text'])
    expect(server.list.every(tool => tool.inputSchema.type === 'object')).toBe(true)
    expect(server.list.find(tool => tool.name === 'get_capture_image')?.inputSchema).toMatchObject({
      properties: { maxWidth: { default: 1280, maximum: 1920, minimum: 1 } },
      required: ['captureId'],
      type: 'object',
    })
    await server.close()
  })
})
