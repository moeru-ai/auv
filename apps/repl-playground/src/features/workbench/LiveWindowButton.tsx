import type { WindowInfo } from '../../backend/types'
import type { LiveVideoSource } from '../../runtime/live-video'

import { Popover } from '@base-ui/react/popover'
import { useState } from 'react'

import { session } from '../../runtime/session'
import { usePlayground } from '../../store'

/**
 * Activity bar entry for the live video: pick a display or a window to watch
 * its encoded stream on the canvas, or stop the one playing. Linux hosts
 * stream windows on Sway only (`auv-driver-linux` `capture/window_stream.rs`);
 * elsewhere their window entries fail with the Runner's reason.
 */
export function LiveWindowButton() {
  const backend = usePlayground(state => state.backend)
  const displays = usePlayground(state => state.displays)
  const playing = usePlayground(state => state.liveVideo)
  const [open, setOpen] = useState(false)
  const [windows, setWindows] = useState<null | WindowInfo[]>(null)
  const [error, setError] = useState<string>()
  const supported = backend?.subscribeVideo !== undefined
  const isPlaying = (source: Pick<LiveVideoSource, 'id' | 'kind'>) => playing?.source.kind === source.kind && playing.source.id === source.id
  const play = (source: LiveVideoSource) => {
    session.setLiveVideo(source)
    setOpen(false)
  }

  return (
    <Popover.Root
      onOpenChange={(next) => {
        setOpen(next)
        if (!next || !backend?.listWindows)
          return
        setWindows(null)
        setError(undefined)
        backend.listWindows()
          .then(setWindows)
          .catch((reason: unknown) => setError(reason instanceof Error ? reason.message : String(reason)))
      }}
      open={open}
    >
      <Popover.Trigger
        aria-label={playing ? `Live video: ${playing.title}` : 'Live video'}
        className={`rounded-md inline-flex size-7 cursor-pointer transition-colors items-center justify-center disabled:(opacity-35 cursor-not-allowed) ${playing ? 'bg-accent/18 text-accent' : 'text-fg-muted hover:(bg-surface-2 text-fg)'}`}
        disabled={!supported}
        title={supported ? 'Live video' : 'The active device has no live video'}
      >
        <span className="i-ph-video-camera text-[15px]" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner align="start" side="right" sideOffset={8}>
          <Popover.Popup className="border border-line rounded-xl bg-surface-1 w-80 shadow-2xl overflow-hidden">
            <div className="px-3 border-b border-line flex h-10 items-center justify-between">
              <Popover.Title className="text-[13px] font-semibold m-0">Live video</Popover.Title>
              {playing && (
                <button
                  className="text-[12px] text-fg-muted px-2 rounded-md h-7 cursor-pointer hover:(text-fg bg-surface-2)"
                  onClick={() => {
                    session.setLiveVideo(null)
                    setOpen(false)
                  }}
                  type="button"
                >
                  Stop
                </button>
              )}
            </div>
            <div className="py-1 max-h-80 overflow-y-auto">
              <p className="text-[11px] text-fg-muted tracking-wide font-semibold m-0 px-3 pb-1 pt-2 uppercase">Displays</p>
              {displays.length === 0 && <p className="text-[12px] text-fg-muted m-0 px-3 py-2">No displays</p>}
              {displays.map(display => (
                <button
                  className={`px-3 py-1.5 text-left flex flex-col w-full cursor-pointer hover:bg-surface-2 ${isPlaying({ id: display.id, kind: 'display' }) ? 'text-accent' : ''}`}
                  key={`display-${display.id}`}
                  onClick={() => play({ bounds: display.frame, id: display.id, kind: 'display', title: display.name ?? display.id })}
                  type="button"
                >
                  <span className="text-[12.5px] truncate">{display.name ?? display.id}</span>
                  <span className="text-[11px] text-fg-muted truncate">{`${display.primary ? 'Primary · ' : ''}${Math.round(display.frame.width)}×${Math.round(display.frame.height)}`}</span>
                </button>
              ))}
              {backend?.listWindows && <p className="text-[11px] text-fg-muted tracking-wide font-semibold m-0 px-3 pb-1 pt-2 uppercase">Windows</p>}
              {error && <p className="text-[12px] text-bad m-0 px-3 py-2">{error}</p>}
              {backend?.listWindows && !error && windows === null && <p className="text-[12px] text-fg-muted m-0 px-3 py-2">Listing windows…</p>}
              {windows?.length === 0 && <p className="text-[12px] text-fg-muted m-0 px-3 py-2">No windows</p>}
              {windows?.map(window => (
                <button
                  className={`px-3 py-1.5 text-left flex flex-col w-full cursor-pointer hover:bg-surface-2 ${isPlaying({ id: window.id, kind: 'window' }) ? 'text-accent' : ''}`}
                  key={`window-${window.id}`}
                  onClick={() => play({ bounds: window.frame, id: window.id, kind: 'window', title: window.title ?? window.id })}
                  type="button"
                >
                  <span className="text-[12.5px] truncate">{window.title || '(untitled)'}</span>
                  <span className="text-[11px] text-fg-muted truncate">{`${window.app ?? window.applicationId ?? ''} · ${Math.round(window.frame.width)}×${Math.round(window.frame.height)}`}</span>
                </button>
              ))}
            </div>
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  )
}
