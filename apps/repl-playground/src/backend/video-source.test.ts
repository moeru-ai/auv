import { describe, expect, it } from 'vitest'

import { videoStreamSelector } from './video-source'

describe('videoStreamSelector', () => {
  it('targets a window by id', () => {
    expect(videoStreamSelector({ id: '42', kind: 'window' })).toEqual({
      selector: { case: 'target', value: { target: { case: 'window', value: { windowId: '42' } } } },
    })
  })

  // Linux streams displays only, so the live video must be able to name one.
  it('targets a display by id', () => {
    expect(videoStreamSelector({ id: 'HEADLESS-1', kind: 'display' })).toEqual({
      selector: { case: 'target', value: { target: { case: 'display', value: { selector: { selector: { case: 'display', value: { displayId: 'HEADLESS-1' } } } } } } },
    })
  })
})
