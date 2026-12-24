import { afterEach, describe, expect, it, vi } from 'vitest'

describe('live source', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.resetModules()
  })

  // ROOT CAUSE:
  //
  // If the storage key constant was declared after the store, reading the
  // remembered source while the store was created hit its temporal dead zone,
  // the `catch` fell back to `displays`, and connecting a device took display
  // snapshots a window-video viewer had opted out of.
  //
  // The fix keeps the key declared before the store is created.
  it('restores a remembered window source when the store is created', async () => {
    vi.stubGlobal('localStorage', { getItem: (key: string) => key === 'auv-playground:live-source' ? 'window' : null, setItem: () => {} })
    vi.resetModules()
    const { usePlayground } = await import('./store')
    expect(usePlayground.getState().liveSource).toBe('window')
  })

  it('defaults to displays', async () => {
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} })
    vi.resetModules()
    const { usePlayground } = await import('./store')
    expect(usePlayground.getState().liveSource).toBe('displays')
  })
})
