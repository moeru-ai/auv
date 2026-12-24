import type { Backend, VideoEvent, VideoSource, WindowInfo } from '../backend/types'

import { usePlayground } from '../store'

/**
 * Live video: the Runner's natively encoded H.264 stream of one window or
 * display (`CaptureStreamService.SubscribeVideo`), decoded with WebCodecs and
 * drawn by the desktop canvas at the source's bounds.
 *
 * NOTICE(playground-video-clock): the latency below assumes the browser and
 * the Runner share a Unix clock. A browser on another host adds the clock
 * offset between the two hosts to every latency figure.
 *
 * Chunks are Annex B with SPS/PPS in every key chunk, so the decoder is
 * configured from the codec string alone (no `description`). Only the newest
 * decoded frame is kept; the canvas draws it on its next animation frame.
 *
 * Latency is measured from the frame's arrival in the Runner (host monotonic
 * clock) to the animation frame after decode, through the clock anchor in
 * `VideoConfig`: the Runner reads its monotonic and Unix clocks together, and
 * the browser on the same host compares Unix times. Compositor and display
 * scan-out after that animation frame are not included.
 */

/** One decoded frame's times, for the HUD and for measurement export. */
export interface LiveVideoSample {
  bytes: number
  /** Unix ms when the decoder returned the frame. */
  decodedAt: number
  key: boolean
  /** Unix ms of the animation frame after decode. */
  presentedAt?: number
  /** Unix ms when the chunk arrived in the browser. */
  receivedAt: number
  sequence: number
  /** Unix ms of the frame's arrival in the Runner (mapped through the clock anchor). */
  sourceArrivalAt: number
}

/** A window or display to play, with where the canvas draws it. */
export interface LiveVideoSource extends VideoSource {
  bounds: WindowInfo['frame']
  title: string
}

export interface LiveVideoState {
  bounds: WindowInfo['frame']
  error?: string
  source: VideoSource
  stats?: LiveVideoStats
  title: string
}

export interface LiveVideoStats {
  codec: string
  encoder: string
  /** Decoded frames per second over the last window. */
  fps: number
  gaps: number
  /** Received video bitrate over the last window, kbit/s. */
  kbps: number
  /** Runner arrival -> presented, p50 over the last window, ms. */
  latencyMs: number
  size: string
}

const STATS_WINDOW_MS = 2000
/**
 * NOTICE(live-video-samples): at most this many decoded-frame samples are
 * kept (an hour at 30 fps, half an hour at 60 fps; ~6 MB). The oldest tenth
 * is dropped at once when the bound is reached, so trimming stays amortized
 * O(1) instead of an O(n) `shift()` per frame.
 */
const MAX_SAMPLES = 108_000
const SAMPLE_TRIM = MAX_SAMPLES / 10
/** Bound both queued input and accepted chunks still waiting for output. */
const MAX_PENDING_FRAMES = 8

class LiveVideo {
  #abort?: AbortController
  #frame: null | VideoFrame = null
  #gaps = 0
  #listeners = new Set<() => void>()
  #samples: LiveVideoSample[] = []

  /** The newest decoded frame, owned by this module; draw it, do not close it. */
  frame(): null | VideoFrame {
    return this.#frame
  }

  onFrame(listener: () => void): () => void {
    this.#listeners.add(listener)
    return () => this.#listeners.delete(listener)
  }

  /** Every decoded frame of the current view, oldest first. */
  samples(): readonly LiveVideoSample[] {
    return this.#samples
  }

  async start(backend: Backend, source: LiveVideoSource): Promise<void> {
    this.stop()
    const playing = { bounds: source.bounds, source: { id: source.id, kind: source.kind }, title: source.title }
    if (!backend.subscribeVideo) {
      usePlayground.setState({ liveVideo: { ...playing, error: 'This device has no live video' } })
      return
    }
    // TODO(playground-video-fallback): without WebCodecs or without a host
    // encoder the live view could fall back to fixed-rate JPEG polling of the
    // source. The error is shown instead until a browser or host without them
    // is in use.
    if (typeof VideoDecoder === 'undefined') {
      usePlayground.setState({ liveVideo: { ...playing, error: 'This browser has no WebCodecs VideoDecoder' } })
      return
    }
    const abort = new AbortController()
    this.#abort = abort
    this.#samples = []
    this.#gaps = 0
    usePlayground.setState({ liveVideo: playing })
    try {
      const events = await backend.subscribeVideo(playing.source, abort.signal)
      await this.#play(events, abort.signal)
    }
    catch (error) {
      if (!abort.signal.aborted) {
        console.warn('Live video failed', error)
        usePlayground.setState(state => ({ liveVideo: state.liveVideo && { ...state.liveVideo, error: error instanceof Error ? error.message : String(error) } }))
      }
    }
  }

  stop(): void {
    this.#abort?.abort()
    this.#abort = undefined
    this.#frame?.close()
    this.#frame = null
    usePlayground.setState({ liveVideo: null })
    this.#notify()
  }

  #notify(): void {
    this.#listeners.forEach(listener => listener())
  }

  async #play(events: AsyncIterable<VideoEvent>, signal: AbortSignal): Promise<void> {
    // Unix ns minus host monotonic ns, from the newest config's clock anchor.
    let clockOffsetNs = 0n
    let encoder = ''
    let codec = ''
    let size = ''
    let decoderConfig: undefined | VideoDecoderConfig
    let receivedBytes: Array<[number, number]> = []
    const pending = new Map<number, Omit<LiveVideoSample, 'decodedAt'>>()
    const decoder = new VideoDecoder({
      error: error => console.warn('Live video decoder error', error),
      output: (frame) => {
        const decodedAt = nowUnixMs()
        const meta = pending.get(frame.timestamp)
        pending.delete(frame.timestamp)
        if (signal.aborted || !meta) {
          frame.close()
          return
        }
        this.#frame?.close()
        this.#frame = frame
        const sample: LiveVideoSample = { ...meta, decodedAt }
        if (this.#samples.length >= MAX_SAMPLES)
          this.#samples.splice(0, SAMPLE_TRIM)
        this.#samples.push(sample)
        // The canvas draws this frame in the coming animation frame.
        requestAnimationFrame(() => {
          sample.presentedAt = nowUnixMs()
        })
        this.#notify()
      },
    })
    const statsTimer = window.setInterval(() => {
      const since = nowUnixMs() - STATS_WINDOW_MS
      receivedBytes = receivedBytes.filter(([at]) => at >= since)
      const recent = this.#samples.filter(sample => sample.decodedAt >= since)
      const latencies = recent.flatMap(sample => sample.presentedAt === undefined ? [] : [sample.presentedAt - sample.sourceArrivalAt]).sort((a, b) => a - b)
      const stats: LiveVideoStats = {
        codec,
        encoder,
        fps: recent.length / (STATS_WINDOW_MS / 1000),
        gaps: this.#gaps,
        kbps: receivedBytes.reduce((total, [, bytes]) => total + bytes, 0) * 8 / STATS_WINDOW_MS,
        latencyMs: latencies.length > 0 ? latencies[Math.floor(latencies.length / 2)]! : Number.NaN,
        size,
      }
      usePlayground.setState(state => ({ liveVideo: state.liveVideo && { ...state.liveVideo, stats } }))
    }, 500)
    let waitingForKey = true
    try {
      for await (const message of events) {
        if (signal.aborted)
          break
        const event = message.event
        if (event.case === 'config') {
          const config = event.value
          if (config.clock)
            clockOffsetNs = config.clock.unixTimeNs - config.clock.hostMonotonicNs
          encoder = config.encoder
          codec = config.codecString
          size = `${config.codedWidth}×${config.codedHeight}`
          decoderConfig = { codec: config.codecString, codedHeight: config.codedHeight, codedWidth: config.codedWidth, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true }
          // Reconfiguration invalidates pending timestamps from the old format.
          decoder.reset()
          pending.clear()
          decoder.configure(decoderConfig)
          waitingForKey = true
        }
        else if (event.case === 'gap') {
          this.#gaps += 1
          waitingForKey = true
        }
        else if (event.case === 'chunk') {
          const chunk = event.value
          if (decoder.decodeQueueSize >= MAX_PENDING_FRAMES || pending.size >= MAX_PENDING_FRAMES) {
            // decodeQueueSize can reach zero before output arrives. Bound the
            // metadata too, discard the whole old GOP, and restart at an IDR.
            decoder.reset()
            pending.clear()
            if (decoderConfig)
              decoder.configure(decoderConfig)
            waitingForKey = true
            this.#gaps += 1
          }
          if (waitingForKey && !chunk.key)
            continue
          waitingForKey = false
          const receivedAt = nowUnixMs()
          receivedBytes.push([receivedAt, chunk.data.byteLength])
          const timestamp = Number(chunk.timestampUs)
          const arrivalNs = chunk.time?.arrivalTimeNs ?? 0n
          pending.set(timestamp, {
            bytes: chunk.data.byteLength,
            key: chunk.key,
            receivedAt,
            sequence: Number(chunk.time?.sourceSequence ?? 0n),
            sourceArrivalAt: Number(arrivalNs + clockOffsetNs) / 1e6,
          })
          decoder.decode(new EncodedVideoChunk({ data: chunk.data, timestamp, type: chunk.key ? 'key' : 'delta' }))
        }
      }
    }
    finally {
      window.clearInterval(statsTimer)
      if (decoder.state !== 'closed')
        decoder.close()
    }
  }
}

function nowUnixMs(): number {
  return performance.timeOrigin + performance.now()
}

export const liveVideo = new LiveVideo()
