import type { Backend, VideoEvent } from '../backend/types'

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { liveVideo } from './live-video'

class FakeChunk {
  timestamp: number
  type: EncodedVideoChunkType
  constructor(init: EncodedVideoChunkInit) {
    this.timestamp = init.timestamp
    this.type = init.type
  }
}

class FakeDecoder {
  static acceptImmediately = false
  static instances: FakeDecoder[] = []
  decoded: Array<{ timestamp: number, type: EncodedVideoChunkType }> = []
  decodeQueueSize = 0
  maxQueued = 0
  state: CodecState = 'unconfigured'

  constructor(private init: { output: (frame: Pick<VideoFrame, 'close' | 'timestamp'>) => void }) {
    FakeDecoder.instances.push(this)
  }

  close() {
    this.decodeQueueSize = 0
    this.state = 'closed'
  }

  configure() {
    this.state = 'configured'
  }

  decode(chunk: EncodedVideoChunk) {
    expect(this.state).toBe('configured')
    this.decoded.push({ timestamp: chunk.timestamp, type: chunk.type })
    if (!FakeDecoder.acceptImmediately)
      this.decodeQueueSize++
    this.maxQueued = Math.max(this.maxQueued, this.decodeQueueSize)
  }

  output(timestamp: number) {
    const frame = { close: vi.fn(), timestamp }
    this.init.output(frame)
    return frame
  }

  reset() {
    this.decodeQueueSize = 0
    this.state = 'unconfigured'
  }
}

const source = { bounds: { height: 100, width: 100, x: 0, y: 0 }, id: '42', kind: 'window' as const, title: 'Video' }

function backend(events: AsyncIterable<VideoEvent>): Backend {
  return {
    beginRun: async () => undefined,
    captureDisplay: async () => { throw new Error('unused capture') },
    captureImage: async () => { throw new Error('unused image') },
    dispose: async () => {},
    endRun: async () => {},
    kind: 'auv',
    label: 'Video fixture',
    listDisplays: async () => [],
    sdk: () => { throw new Error('unused SDK') },
    subscribeVideo: async () => events,
  }
}

function chunk(sequence: number, key = false): VideoEvent {
  return {
    $typeName: 'auv.api.driver.v1.SubscribeVideoResponse',
    event: {
      case: 'chunk',
      value: {
        $typeName: 'auv.api.driver.v1.VideoChunk',
        data: new Uint8Array([sequence]),
        encodedTimeNs: 0n,
        key,
        sentTimeNs: 0n,
        time: { $typeName: 'auv.api.driver.v1.FrameTime', arrivalTimeNs: 0n, sourceKind: 0, sourceSequence: BigInt(sequence) },
        timestampUs: BigInt(sequence),
      },
    },
  }
}

function config(): VideoEvent {
  return {
    $typeName: 'auv.api.driver.v1.SubscribeVideoResponse',
    event: {
      case: 'config',
      value: {
        $typeName: 'auv.api.driver.v1.VideoConfig',
        codec: 1,
        codecString: 'avc1.64002a',
        codedHeight: 100,
        codedWidth: 100,
        encoder: 'fake',
        encoderFallbackReason: '',
        hardware: true,
        targetBitrateKbps: 1000,
      },
    },
  }
}

describe('live video decoder capacity', () => {
  beforeEach(() => {
    FakeDecoder.instances = []
    FakeDecoder.acceptImmediately = false
    vi.stubGlobal('VideoDecoder', FakeDecoder)
    vi.stubGlobal('EncodedVideoChunk', FakeChunk)
    vi.stubGlobal('window', { clearInterval, setInterval })
    vi.stubGlobal('requestAnimationFrame', vi.fn())
  })

  afterEach(() => {
    liveVideo.stop()
    vi.unstubAllGlobals()
  })

  // ROOT CAUSE:
  // A slow WebCodecs decoder accepted every transport chunk, growing its input
  // queue and metadata without bound. Overload must resume at a key frame.
  it('bounds queued decode requests and resumes at the next key frame', async () => {
    async function* events() {
      yield config()
      yield chunk(1, true)
      for (let sequence = 2; sequence <= 100; sequence++)
        yield chunk(sequence)
      yield chunk(101, true)
    }
    await liveVideo.start(backend(events()), source)
    const decoder = FakeDecoder.instances[0]!
    expect(decoder.maxQueued).toBeLessThanOrEqual(8)
    expect(decoder.decoded.length).toBeLessThanOrEqual(9)
    expect(decoder.decoded.at(-1)).toEqual({ timestamp: 101, type: 'key' })
  })

  it('bounds metadata even when input is consumed without producing frames', async () => {
    FakeDecoder.acceptImmediately = true
    let stale: ReturnType<FakeDecoder['output']> | undefined
    async function* events() {
      yield config()
      yield chunk(1, true)
      for (let sequence = 2; sequence <= 100; sequence++)
        yield chunk(sequence)
      const decoder = FakeDecoder.instances[0]!
      // Superseded output must have no matching metadata after the reset.
      stale = decoder.output(1)
      yield chunk(101, true)
      decoder.output(101)
    }
    await liveVideo.start(backend(events()), source)
    expect(stale?.close).toHaveBeenCalledOnce()
    expect(FakeDecoder.instances[0]!.decoded.length).toBeLessThanOrEqual(9)
    expect(liveVideo.samples().map(sample => sample.sequence)).toEqual([101])
  })

  it('closes the decoder when stopped during overload', async () => {
    async function* events() {
      yield config()
      yield chunk(1, true)
      for (let sequence = 2; sequence <= 100; sequence++) {
        if (sequence === 30)
          liveVideo.stop()
        yield chunk(sequence)
      }
    }
    await liveVideo.start(backend(events()), source)
    expect(FakeDecoder.instances[0]!.state).toBe('closed')
    expect(FakeDecoder.instances[0]!.maxQueued).toBeLessThanOrEqual(8)
    expect(liveVideo.frame()).toBeNull()
  })
})
