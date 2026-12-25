import type { RunnerClient } from '@auv-js/sdk'

import type { VideoSource } from './types'

type StreamSelector = NonNullable<SubscribeVideoRequest['stream']>
type SubscribeVideoRequest = Parameters<RunnerClient['captureStreams']['subscribeVideo']>[0]

/** The `SubscribeVideo` stream selector of a live video source. */
export function videoStreamSelector(source: VideoSource): StreamSelector {
  if (source.kind === 'window')
    return { selector: { case: 'target', value: { target: { case: 'window', value: { windowId: source.id } } } } }
  return { selector: { case: 'target', value: { target: { case: 'display', value: { selector: { selector: { case: 'display', value: { displayId: source.id } } } } } } } }
}
