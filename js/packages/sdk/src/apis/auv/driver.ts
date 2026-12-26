import type {
  DescMessage,
  DescMethodBiDiStreaming,
  DescMethodServerStreaming,
  DescMethodUnary,
  MessageInitShape,
  MessageShape,
} from '@bufbuild/protobuf'
import type { DurationSchema } from '@bufbuild/protobuf/wkt'

import type { FocusTextRequestSchema } from '../../gen/auv/api/driver/v1/accessibility_pb'
import type { ActivateApplicationRequestSchema } from '../../gen/auv/api/driver/v1/application_pb'
import type { CaptureRefSchema, CaptureResolution, GetCaptureImageRequestSchema, ImageFrameSchema } from '../../gen/auv/api/driver/v1/capture_pb'
import type { SubscribeFramesResponse, SubscribeVideoResponse } from '../../gen/auv/api/driver/v1/capture_stream_pb'
import type { Display, DisplaySelectorSchema } from '../../gen/auv/api/driver/v1/display_pb'
import type { LogicalSizeSchema, PositionSchema, ScreenPointSchema, ScreenRectSchema } from '../../gen/auv/api/driver/v1/geometry_pb'
import type {
  ClickOptionsSchema,
  InputActionResult,
  KeyboardInputSchema,
  MoveMouseRequestSchema,
  MoveMouseStreamResponse,
  PasteTextOptionsSchema,
  PerformKeyboardInputsRequestSchema,
  PressKeysOptionsSchema,
  PressKeysRequestSchema,
  ScrollMotionSchema,
  ScrollOptionsSchema,
  ScrollSchema,
  ScrollUntilBeginSchema,
  ScrollUntilCompleted,
  ScrollUntilUpdate,
  ScrollVelocitySchema,
  ScrollWindowWithMotionResponse,
  StreamScrollBeginSchema,
  StreamScrollCompleted,
  StreamWindowScrollResponse,
  TypeTextOptionsSchema,
} from '../../gen/auv/api/driver/v1/input_pb'
import type { ShowOverlayRequestSchema } from '../../gen/auv/api/driver/v1/overlay_pb'
import type {
  FindDisplayTextRequestSchema,
  FindWindowTextRequestSchema,
  RecognizeTextRequestSchema,
} from '../../gen/auv/api/driver/v1/text_recognition_pb'
import type { ListWindowsRequestSchema, Window, WindowRef, WindowSelectorSchema } from '../../gen/auv/api/driver/v1/window_pb'
import type { WindowMutationResult } from '../../gen/auv/api/driver/v1/window_service_pb'
import type { ImageEncoding } from '../../gen/auv/api/image/v1/image_pb'
import type { AuvConnection, TypedDuplexCall } from '../../transport/connection'
import type { OperationOptions } from '../../transport/types'
import type { WithMillis } from './duration'

import { create } from '@bufbuild/protobuf'

import { MediaService } from '../../gen/auv/api/driver/macos/v1/media_control_pb'
import { PermissionService } from '../../gen/auv/api/driver/macos/v1/permission_pb'
import { AccessibilityService } from '../../gen/auv/api/driver/v1/accessibility_pb'
import { ApplicationService } from '../../gen/auv/api/driver/v1/application_pb'
import { CaptureService } from '../../gen/auv/api/driver/v1/capture_pb'
import { CaptureStreamService } from '../../gen/auv/api/driver/v1/capture_stream_pb'
import { DisplayService } from '../../gen/auv/api/driver/v1/display_service_pb'
import { InputPolicy, InputService } from '../../gen/auv/api/driver/v1/input_pb'
import { OverlayService } from '../../gen/auv/api/driver/v1/overlay_pb'
import { TextService } from '../../gen/auv/api/driver/v1/text_recognition_pb'
import { WindowSchema, WindowStateTarget } from '../../gen/auv/api/driver/v1/window_pb'
import { WindowService } from '../../gen/auv/api/driver/v1/window_service_pb'
import { AuvProtocolError } from '../../transport/errors'
import { durationsFromMillis } from './duration'
import { center } from './geometry'
import { invokeDuplex, invokeServerStream, invokeUnary } from './invoke'

/** Pixels fetched from the Runner. `data` is RGBA8 rows for `ImageEncoding.RGBA`, otherwise PNG, JPEG or lossless WebP bytes. */
export interface CaptureImage {
  data: Uint8Array
  encoding: ImageEncoding
  height: number
  width: number
}
/** How `captures.image` shapes pixels: crop to `region`, fit inside `maxSize`, then encode (RGBA by default). */
export interface CaptureImageOptions extends InputFields<typeof GetCaptureImageRequestSchema, 'capture'>, OperationOptions {}

/**
 * Capture call options. `resolution` defaults to native (backing pixels, 2x
 * on Retina); `CaptureResolution.LOGICAL` takes one pixel per point for
 * display and motion checks.
 */
export interface CaptureOptions extends OperationOptions {
  resolution?: CaptureResolution
}
/**
 * A capture held by the Runner: its ID, its `CaptureRef`, or a `CapturedFrame`
 * returned by a capture, find-text, or scroll-until call (structurally typed,
 * so plain objects work).
 */
export type CaptureTarget = string | { captureId: string } | { ref?: { captureId: string } }

export interface FindDisplayTextOptions extends InputFields<typeof FindDisplayTextRequestSchema, 'query' | 'selector'>, OperationOptions {}

export interface FindWindowTextOptions extends InputFields<typeof FindWindowTextRequestSchema, 'query' | 'window'>, OperationOptions {}

/**
 * `windows.list` options. By default the listing has every window a user could
 * switch to, minimized windows and windows on other desktops included.
 * `excludeOtherDesktops` keeps windows whose desktop is unknown.
 */
export interface ListWindowsOptions extends InputFields<typeof ListWindowsRequestSchema, never>, OperationOptions {}

/**
 * Where a pointer action lands (*provisional* name):
 *
 * - a `Position`, with an explicit `coordinateSpace` (screen, display or window);
 * - an object with screen-space `bounds`, such as a text match: its center;
 * - a plain `{ x, y }`: window-local for a `WindowClient`, screen space for `input`.
 *
 * Window-scoped calls convert screen and display positions with the window's
 * current frame on the Runner.
 */
export type PointTarget = Init<typeof PositionSchema> | { bounds?: Init<typeof ScreenRectSchema> } | { x: number, y: number }

export interface PressKeyOptions extends OperationOptions {
  settle?: Init<typeof DurationSchema>
}

/** What `recognizeText` reads: a Runner-held capture, or a caller-owned image (`frame`, pixels are sent). */
export type RecognitionSource = CaptureTarget | { frame: Init<typeof ImageFrameSchema> }

export interface RecognizeTextOptions extends InputFields<typeof RecognizeTextRequestSchema, 'source'>, OperationOptions {}

export interface RunnerClient {
  readonly accessibility: {
    focusText: (request: Init<typeof FocusTextRequestSchema>, options?: OperationOptions) => Promise<Shape<typeof AccessibilityService.method.focusText.output>>
  }
  readonly applications: {
    /**
     * Brings an application to the front by the application ID that
     * `windows.list` reports on the Runner's platform: a bundle ID on macOS,
     * a process image name on Windows. The response names the ID kind, the
     * activation method and whether the application was then observed in
     * front. Linux Runners reject the call as UNIMPLEMENTED.
     */
    activate: (request: Init<typeof ActivateApplicationRequestSchema>, options?: OperationOptions) => Promise<Shape<typeof ApplicationService.method.activateApplication.output>>
  }
  /**
   * Explicit pixel access. Captures return a reference and metadata; pixels
   * leave the Runner only through this call. A reference fails with
   * NOT_FOUND once the Runner evicted or expired it.
   */
  readonly captures: {
    image: (capture: CaptureTarget, options?: CaptureImageOptions) => Promise<CaptureImage>
  }
  /**
   * EXPERIMENTAL: Runner-owned capture stream leases and frame metadata;
   * never raw pixels. Fetch a frame's pixels with `captures.image` on its
   * `CaptureRef`. `subscribeVideo` streams natively encoded H.264 access
   * units for a live viewer (WebCodecs-ready Annex B, a `config` event before
   * the first chunk, a `gap` event before a viewer resumes at a key chunk).
   * TODO(capture-stream-recording): stream recording wrappers land with
   * their slice.
   */
  readonly captureStreams: {
    close: (request: Init<typeof CaptureStreamService.method.closeCaptureStream.input>, options?: OperationOptions) => Promise<Shape<typeof CaptureStreamService.method.closeCaptureStream.output>>
    open: (request: Init<typeof CaptureStreamService.method.openCaptureStream.input>, options?: OperationOptions) => Promise<Shape<typeof CaptureStreamService.method.openCaptureStream.output>>
    subscribeFrames: (request: Init<typeof CaptureStreamService.method.subscribeFrames.input>, options?: OperationOptions) => Promise<AsyncIterable<SubscribeFramesResponse>>
    subscribeVideo: (request: Init<typeof CaptureStreamService.method.subscribeVideo.input>, options?: OperationOptions) => Promise<AsyncIterable<SubscribeVideoResponse>>
  }
  readonly displays: {
    capture: (selector?: Init<typeof DisplaySelectorSchema>, options?: StreamCaptureOptions) => Promise<Shape<typeof DisplayService.method.captureDisplay.output>>
    captureRegion: (region: Init<typeof ScreenRectSchema>, selector?: Init<typeof DisplaySelectorSchema>, options?: CaptureOptions) => Promise<Shape<typeof DisplayService.method.captureDisplayRegion.output>>
    findText: (selector: Init<typeof DisplaySelectorSchema> | undefined, query: string, options?: FindDisplayTextOptions) => Promise<Shape<typeof DisplayService.method.findDisplayText.output>>
    list: (options?: OperationOptions) => Promise<readonly Display[]>
  }
  readonly input: {
    /**
     * Clicks at a point. A window position is delivered to that window under
     * `clickOptions.policy` and `windowStrategy`; a screen or display position
     * is a global click, which takes neither (the Runner rejects them).
     */
    click: (target: PointTarget, clickOptions?: Init<typeof ClickOptionsSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.clickPoint.output>>
    createMouse: (request: Init<typeof InputService.method.createMouse.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.createMouse.output>>
    dragMouse: (request: Init<typeof InputService.method.dragMouse.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.dragMouse.output>>
    holdKeys: (request: Init<typeof InputService.method.holdKeys.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.holdKeys.output>>
    /**
     * Runs ordered keyboard actions (`press`, `typeText`, `pasteText`) on one
     * explicit recipient: a window, an application, or the foreground. The
     * Runner validates every action before delivering any; an error carries
     * how far delivery got. Older Runners reject the call as UNIMPLEMENTED.
     */
    keyboard: (request: Init<typeof PerformKeyboardInputsRequestSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.performKeyboardInputs.output>>
    keyDown: (request: Init<typeof InputService.method.keyDown.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.keyDown.output>>
    keyUp: (request: Init<typeof InputService.method.keyUp.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.keyUp.output>>
    mouseDown: (request: Init<typeof InputService.method.mouseDown.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.mouseDown.output>>
    mouseUp: (request: Init<typeof InputService.method.mouseUp.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.mouseUp.output>>
    moveMouse: (request: Init<typeof MoveMouseRequestSchema>, options?: OperationOptions) => Promise<AsyncIterable<MoveMouseStreamResponse>>
    pasteText: (text: string, inputOptions?: Init<typeof PasteTextOptionsSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.pasteText.output>>
    /** Legacy: presses a key or shortcut string in whichever app has keyboard focus. Prefer `pressKeys`. */
    pressKey: (key: string, options?: PressKeyOptions) => Promise<Shape<typeof InputService.method.pressKeys.output>>
    /** One key combination, optionally repeated, on an explicit recipient; see `keyboard`. */
    pressKeys: (request: Init<typeof PressKeysRequestSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.pressKeys.output>>
    removeMouse: (request: Init<typeof InputService.method.deleteMouse.input>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.deleteMouse.output>>
    streamMouseMotion: (options?: OperationOptions) => Promise<TypedDuplexCall<typeof InputService.method.streamMouseMotion.input, typeof InputService.method.streamMouseMotion.output>>
    /**
     * Types into whichever app has keyboard focus when the call arrives. To
     * type into a specific window, use `WindowClient.typeText` or `keyboard`.
     */
    typeText: (text: string, inputOptions?: Init<typeof TypeTextOptionsSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.typeText.output>>
  }
  readonly macos: {
    readonly media: {
      nextTrack: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.skipToNextTrack.output>>
      nowPlaying: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.getNowPlaying.output>>
      pause: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.pauseMedia.output>>
      play: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.playMedia.output>>
      previousTrack: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.skipToPreviousTrack.output>>
      togglePlayPause: (options?: OperationOptions) => Promise<Shape<typeof MediaService.method.toggleMediaPlayback.output>>
    }
    readonly permissions: {
      probe: (options?: OperationOptions) => Promise<Shape<typeof PermissionService.method.probePermissions.output>>
    }
  }
  readonly overlay: {
    remove: (options?: OperationOptions) => Promise<void>
    show: (request: Init<typeof ShowOverlayRequestSchema>, options?: OperationOptions) => Promise<void>
  }
  /** Runs OCR on a Runner-held capture (no pixels travel) or on `{ frame }`, a caller-owned image. */
  recognizeText: (source: RecognitionSource, options?: RecognizeTextOptions) => Promise<Shape<typeof TextService.method.recognizeText.output>>
  readonly windows: {
    /**
     * A client for a window on this route, without a call. Takes a client from any route
     * (for example an earlier Run), a listed or resolved `Window`, a
     * `WindowRef`, or a window ID. Window references are Device resources,
     * not Run resources, so this is how a window outlives a Run.
     */
    from: (target: WindowTarget) => WindowClient
    /**
     * The window `target` names, read fresh (`GetWindow`) and bound to this
     * route. Rejects with an `AuvRpcError` (`rpcCode` 5, NOT_FOUND) once it is gone.
     */
    get: (target: WindowTarget, options?: OperationOptions) => Promise<WindowClient>
    /** Lists windows as ready-to-use clients carrying their metadata and state. */
    list: (options?: ListWindowsOptions) => Promise<readonly WindowClient[]>
    /**
     * The window a selector names, such as `{ applicationId: 'com.apple.TextEdit' }`
     * for that app's main visible window. Takes a `WindowQuery` or the full
     * `WindowSelector`.
     */
    resolve: (selector: Init<typeof WindowSelectorSchema> | WindowQuery, options?: OperationOptions) => Promise<WindowClient>
  }
}

export interface RunnerRouteOptions extends OperationOptions {
  deviceId?: string
  runId?: string
  runnerClass: string
}

/** Begin parameters for `scrollStream`; the window comes from the client. */
export type ScrollStreamBegin = InputFields<typeof StreamScrollBeginSchema, 'point' | 'window'> & { point: PointTarget }

export interface ScrollStreamController {
  cancel: () => Promise<void>
  /** Started, progress (latest value), and completed events. */
  readonly events: AsyncIterable<StreamWindowScrollResponse>
  setVelocity: (velocity: Init<typeof ScrollVelocitySchema>) => Promise<void>
  stop: () => Promise<void>
}

export interface ScrollUntilCallOptions extends OperationOptions {
  /** Receives every update in order, including the last one. */
  onUpdate?: (update: ScrollUntilUpdate) => Promise<void> | void
  /**
   * Client-side stop predicate. Returning `true` stops the loop with reason
   * `predicateSatisfied`. The Runner waits for each answer, and does not ask
   * about updates it already ends itself (`update.stop`).
   */
  until?: (update: ScrollUntilUpdate) => boolean | Promise<boolean>
}
/**
 * `scrollUntil` begin fields; the window, point, and decision mode come from
 * the call. Without a `condition`, the loop stops at the end (no visual motion).
 * Omitted `maxSteps`, `noMotionConfirmations` and `settle` take the
 * Runner's defaults (`SCROLL_UNTIL_DEFAULTS`), the same as
 * `auv invoke window.scrollUntil`.
 * Updates carry the capture by reference (fetch pixels with
 * `captures.image`) and the recognized text unless `output.omitText` is set.
 */
export type ScrollUntilOptions = InputFields<typeof ScrollUntilBeginSchema, 'awaitDecisions' | 'point' | 'window'>

/** One generator step for `scrollWith`. Velocities are logical px/s. */
export interface ScrollWithStep {
  holdMs?: number
  velocityX?: number
  velocityY?: number
}

/**
 * EXPERIMENTAL (*provisional* name): options of a window or display capture,
 * which answers from an open capture stream of its target and resolution
 * (see `captureStreams.open`). `maxStreamFrameAge` (milliseconds or a
 * Duration) is the oldest stream frame the capture accepts; absence lets the
 * Runner use two frame intervals of the stream, at most 100 ms. An older
 * frame makes the capture one-shot, and `CapturedFrame.streamFallback` says
 * why. It is not a fence for "the frame after this input".
 *
 * Region captures are always one-shot, so `displays.captureRegion` keeps
 * `CaptureOptions`.
 */
export interface StreamCaptureOptions extends CaptureOptions {
  maxStreamFrameAge?: Init<typeof DurationSchema>
}

export interface WindowClient {
  capture: (options?: StreamCaptureOptions) => Promise<Shape<typeof WindowService.method.captureWindow.output>>
  /** Clicks in this window; see `PointTarget` for what `target` accepts. */
  click: (target: PointTarget, clickOptions?: Init<typeof ClickOptionsSchema>, options?: OperationOptions) => Promise<Shape<typeof InputService.method.clickPoint.output>>
  findText: (query: string, options?: FindWindowTextOptions) => Promise<Shape<typeof WindowService.method.findWindowText.output>>
  /** Window ID; the same as `window.ref.windowId`. */
  readonly id: string
  /** Maximizes this window. On macOS it fills the visible frame of the window's display; `unmaximize` restores the frame the same Runner recorded. */
  maximize: (options?: OperationOptions) => Promise<WindowMutationResult>
  /** Minimizes this window and remembers whether it was maximized, for `unminimize`. */
  minimize: (options?: OperationOptions) => Promise<WindowMutationResult>
  /**
   * Pastes text into this window through the clipboard. Same policy default
   * and focus rules as `typeText`.
   */
  pasteText: (text: string, pasteOptions?: WindowPasteTextOptions, options?: OperationOptions) => Promise<InputActionResult>
  /**
   * Presses one key combination in this window, e.g. `'cmd+a'`, `['cmd', 'a']`
   * or `'return'`, optionally repeated. Strings split as `splitKeyCombination`
   * does. Same policy default and focus rules as `typeText`.
   */
  pressKeys: (keys: readonly string[] | string, pressOptions?: WindowPressKeysOptions, options?: OperationOptions) => Promise<InputActionResult>
  /**
   * A fresh read of this window (`GetWindow`): its frame and state now. The
   * `window` snapshot of this client does not change.
   */
  refresh: (options?: OperationOptions) => Promise<Window>
  /**
   * Wheel-scrolls at a point in this window. Deltas are logical pixels: positive
   * `deltaY` scrolls toward later content (down) and positive `deltaX` scrolls
   * right, like DOM `WheelEvent`. The result is delivery evidence only.
   */
  scroll: (point: PointTarget, scroll: Init<typeof ScrollSchema>, scrollOptions?: Init<typeof ScrollOptionsSchema>, options?: OperationOptions) => Promise<Shape<typeof WindowService.method.scrollWindow.output>>
  /**
   * Spreads one scroll over time with a timing function and streams
   * `started`, `progress`, and `completed` events. Aborting `options.signal`
   * stops the remaining samples. Totals use the same logical-pixel,
   * positive-down convention as `scroll`.
   */
  scrollMotion: (point: PointTarget, motion: Init<typeof ScrollMotionSchema>, scrollOptions?: Init<typeof ScrollOptionsSchema>, options?: OperationOptions) => Promise<AsyncIterable<ScrollWindowWithMotionResponse>>
  /**
   * Opens a live scroll stream. Delivery starts at zero velocity; steer it
   * with `setVelocity` (logical px/s, positive = down/right). Every update
   * renews `begin.lease`; without renewal the stream ramps to zero and
   * completes. Aborting `options.signal` disconnects and stops delivery.
   */
  scrollStream: (begin: ScrollStreamBegin, options?: OperationOptions) => Promise<ScrollStreamController>
  /**
   * Scrolls in steps and observes after each step on the Runner until no
   * visual motion remains, the query text appears (`condition.case ===
   * 'textVisible'`), `options.until` returns `true`, or `maxSteps` runs out.
   * Resolves with the completion. An end stop means no visual progress was
   * observed, not proof that no more content exists.
   */
  scrollUntil: (point: PointTarget, request: ScrollUntilOptions, options?: ScrollUntilCallOptions) => Promise<ScrollUntilCompleted>
  /**
   * Drives a live scroll stream from a (possibly async) generator. Each yielded
   * step sets the velocity and holds it for `holdMs` (default 100), renewing the
   * lease while it holds. The stream stops (ramping down) when the generator
   * finishes, and resolves with the completion event.
   */
  scrollWith: (steps: AsyncIterable<ScrollWithStep> | Iterable<ScrollWithStep>, begin: ScrollStreamBegin, options?: OperationOptions) => Promise<StreamScrollCompleted>
  /**
   * Raises this window and gives it keyboard focus, bringing its application to
   * the front. A minimized window rejects with FAILED_PRECONDITION. The result
   * reports the focus disturbance and `afterState.isFocused`.
   */
  setFocus: (options?: OperationOptions) => Promise<WindowMutationResult>
  /**
   * Moves and/or resizes this window. A maximized window becomes normal at
   * the new frame. A minimized or full-screen window rejects with
   * FAILED_PRECONDITION: call `setState(WindowStateTarget.NORMAL)` first. A
   * window the app settled at another frame resolves with `adjustedByApp`.
   */
  setFrame: (frame: WindowFrameInit, options?: OperationOptions) => Promise<WindowMutationResult>
  /** Moves this window; `setFrame({ origin })`. */
  setPosition: (origin: Init<typeof ScreenPointSchema>, options?: OperationOptions) => Promise<WindowMutationResult>
  /** Resizes this window; `setFrame({ size })`. */
  setSize: (size: Init<typeof LogicalSizeSchema>, options?: OperationOptions) => Promise<WindowMutationResult>
  /** Moves this window to `NORMAL`, `MINIMIZED` or `MAXIMIZED`; a window already there resolves without a change. */
  setState: (state: WindowStateTarget, options?: OperationOptions) => Promise<WindowMutationResult>
  /**
   * Types text into this window. `typeOptions.policy` defaults to
   * `InputPolicy.FOREGROUND_PREFERRED`: the window is brought to the front and
   * focused first, so text cannot land in another app. Background policies
   * post to the window's process without activating it, so the control must
   * already have keyboard focus; a background click does not give it focus in
   * every app (it did not in NetEase Cloud Music). The result is delivery
   * evidence, not proof the text arrived.
   */
  typeText: (text: string, typeOptions?: Init<typeof TypeTextOptionsSchema>, options?: OperationOptions) => Promise<InputActionResult>
  /** Leaves maximized (`setState(NORMAL)`). */
  unmaximize: (options?: OperationOptions) => Promise<WindowMutationResult>
  /**
   * Restores this window from minimized to the state it had before the last
   * `minimize()` through this Runner client (`MAXIMIZED` if it was maximized).
   * Without one, it restores to `NORMAL`, which also leaves maximized for a
   * window that is not minimized.
   */
  unminimize: (options?: OperationOptions) => Promise<WindowMutationResult>
  /**
   * Metadata from the call that produced this client (`resolve` or `list`),
   * or just the reference for a client bound with `windows.client`. It is a
   * snapshot: the Runner re-resolves the window before every operation.
   */
  readonly window: Window
}

/**
 * A new outer frame for `WindowClient.setFrame`, in logical screen points. An
 * omitted `origin` keeps the position; an omitted `size` keeps the size.
 */
export interface WindowFrameInit {
  origin?: Init<typeof ScreenPointSchema>
  size?: Init<typeof LogicalSizeSchema>
}

/** Options for `WindowClient.pasteText`; `policy` defaults to `InputPolicy.FOREGROUND_PREFERRED`. */
export type WindowPasteTextOptions = Init<typeof PasteTextOptionsSchema> & { policy?: InputPolicy }

/** Options for `WindowClient.pressKeys`; `policy` defaults to `InputPolicy.FOREGROUND_PREFERRED`. */
export type WindowPressKeysOptions = InputFields<typeof PressKeysOptionsSchema, 'keys'> & { policy?: InputPolicy }
/**
 * What a Runner uses for an omitted scroll-until field: 50 steps, 2 no-motion
 * confirmations and 400 ms settle. `scrollUntil` leaves omitted fields unset
 * and the Runner applies these; use them where JavaScript stands in for a
 * Runner, such as a mock.
 * NOTICE(scroll-until-defaults): mirrors
 * `auv_scan::ScrollWindowUntilRequest::DEFAULT_*`, which the Runner and the CLI use.
 * JavaScript cannot read them, so change both together.
 */
export const SCROLL_UNTIL_DEFAULTS = {
  maxSteps: 50,
  noMotionConfirmations: 2,
  settle: { nanos: 400_000_000, seconds: 0n },
} as const

/**
 * The short form of a `WindowSelector`: at most one application field and at
 * most one title field. With no application the frontmost app is used; with
 * no title, its main visible window.
 */
export interface WindowQuery {
  applicationId?: string
  appName?: string
  /** The frontmost app; the default when no application field is given. */
  frontmost?: boolean
  pid?: number
  /** The exact window title. */
  title?: string
  titleContains?: string
}

/** Anything that names one window: a client, a `Window`, a `WindowRef`, or a window ID. */
export type WindowTarget = string | Window | WindowClient | WindowRef

type CoordinateSpaceInit = NonNullable<Init<typeof PositionSchema>['coordinateSpace']>

/** A duplex call whose `send` takes millisecond Durations like the other Runner calls. */
type DuplexCall<I extends DescMessage, O extends DescMessage> = Omit<TypedDuplexCall<I, O>, 'send'> & { send: (input: Init<I>) => Promise<void> }
// Every Duration a caller passes may be milliseconds; the call wrappers convert them.
type Init<T extends DescMessage> = WithMillis<MessageInitShape<T>>

type InputFields<T extends DescMessage, K extends keyof Init<T>> = Omit<Init<T>, '$typeName' | K>

type Shape<T extends DescMessage> = MessageShape<T>

/** Binds first-party Driver capabilities to one existing Runner route. */
export function createRunnerClient(connection: AuvConnection, route: RunnerRouteOptions): RunnerClient {
  const callOptions = (options?: OperationOptions): OperationOptions => ({
    signal: combineSignals(route.signal, options?.signal),
  })
  const unary = <I extends DescMessage, O extends DescMessage>(
    method: DescMethodUnary<I, O>,
    request: Init<I>,
    options?: OperationOptions,
  ) => invokeUnary(connection, {
    ...route,
    input: method.input,
    method: method.name,
    output: method.output,
    request: durationsFromMillis(method.input, request),
    service: method.parent.typeName,
    ...callOptions(options),
  })
  const serverStream = <I extends DescMessage, O extends DescMessage>(
    method: DescMethodServerStreaming<I, O>,
    request: Init<I>,
    options?: OperationOptions,
  ) => invokeServerStream(connection, {
    ...route,
    input: method.input,
    method: method.name,
    output: method.output,
    request: durationsFromMillis(method.input, request),
    service: method.parent.typeName,
    ...callOptions(options),
  })
  const duplex = async <I extends DescMessage, O extends DescMessage>(
    method: DescMethodBiDiStreaming<I, O>,
    options?: OperationOptions,
  ): Promise<DuplexCall<I, O>> => {
    const call = await invokeDuplex(connection, {
      ...route,
      input: method.input,
      method: method.name,
      output: method.output,
      service: method.parent.typeName,
      ...callOptions(options),
    })
    return { ...call, send: input => call.send(durationsFromMillis(method.input, input)) }
  }
  const openScrollStream = async (windowId: string, begin: ScrollStreamBegin, options?: OperationOptions): Promise<ScrollStreamController> => {
    const call = await duplex(WindowService.method.streamWindowScroll, options)
    await call.send({ event: { case: 'begin', value: { ...begin, point: positionOf(begin.point, { case: 'windowId', value: windowId }), window: { windowId } } } })
    return {
      cancel: () => call.send({ event: { case: 'cancel', value: {} } }),
      events: call.responses,
      setVelocity: velocity => call.send({ event: { case: 'setVelocity', value: { velocity } } }),
      stop: () => call.send({ event: { case: 'stop', value: {} } }),
    }
  }
  /** A fresh read of one window; the Runner answers NOT_FOUND once it is gone. */
  const findWindow = async (id: string | undefined, options?: OperationOptions): Promise<Window> => {
    const found = (await unary(WindowService.method.getWindow, { window: { windowId: id } }, options)).window
    if (!found)
      throw new AuvProtocolError('GetWindowResponse omitted window')
    return found
  }
  /**
   * The state each window had before its last `minimize()` through this client,
   * so `unminimize()` can return to it.
   */
  const beforeMinimize = new Map<string, WindowStateTarget>()
  const mutationResult = (response: { result?: WindowMutationResult }, rpc: string): WindowMutationResult => {
    if (!response.result)
      throw new AuvProtocolError(`${rpc}Response omitted result`)
    return response.result
  }
  const window = (metadata: Window): WindowClient => {
    const id = metadata.ref?.windowId
    if (id === undefined || id.length === 0)
      throw new AuvProtocolError('Window omitted ref.windowId')
    // Keyboard recipients must name the owning process, so the Runner can
    // refuse a window ID that now belongs to another app. A client bound from
    // a bare ID or ref looks it up once per call.
    const keyboard = async (input: Init<typeof KeyboardInputSchema>, options?: OperationOptions): Promise<InputActionResult> => {
      const recipient = metadata.processId ? metadata : await findWindow(id, options)
      const response = await unary(InputService.method.performKeyboardInputs, {
        inputs: [input],
        target: { recipient: { case: 'window', value: recipient } },
      }, options)
      const action = response.actions[0]
      if (!action)
        throw new AuvProtocolError('PerformKeyboardInputsResponse omitted the action result')
      return action
    }
    const local = { case: 'windowId', value: id } as const
    const setState = async (state: WindowStateTarget, options?: OperationOptions): Promise<WindowMutationResult> =>
      mutationResult(await unary(WindowService.method.setWindowState, { state, window: { windowId: id } }, options), 'SetWindowState')
    const setFrame = async (frame: WindowFrameInit, options?: OperationOptions): Promise<WindowMutationResult> => {
      if (frame.origin === undefined && frame.size === undefined)
        throw new TypeError('setFrame needs an origin, a size, or both')
      return mutationResult(await unary(WindowService.method.setWindowFrame, { ...frame, window: { windowId: id } }, options), 'SetWindowFrame')
    }
    return {
      capture: ({ maxStreamFrameAge, resolution, ...options } = {}) => unary(WindowService.method.captureWindow, { maxStreamFrameAge, resolution, window: { windowId: id } }, options),
      click: (target, clickOptions, options) => unary(InputService.method.clickPoint, {
        options: clickOptions,
        position: positionOf(target, local),
        window: { windowId: id },
      }, options),
      findText: (query, options = {}) => {
        const { signal, ...request } = options
        return unary(WindowService.method.findWindowText, {
          ...request,
          query,
          window: { windowId: id },
        }, { signal })
      },
      id,
      maximize: options => setState(WindowStateTarget.MAXIMIZED, options),
      minimize: async (options) => {
        const result = await setState(WindowStateTarget.MINIMIZED, options)
        // A window that was already minimized keeps the state remembered before.
        if (result.beforeState?.isMinimized !== true)
          beforeMinimize.set(id, result.beforeState?.isMaximized === true ? WindowStateTarget.MAXIMIZED : WindowStateTarget.NORMAL)
        return result
      },
      pasteText: (text, { policy, ...pasteOptions } = {}, options) => keyboard({
        action: { case: 'pasteText', value: { options: pasteOptions, policy: policy || InputPolicy.FOREGROUND_PREFERRED, text } },
      }, options),
      pressKeys: (keys, { policy, ...pressOptions } = {}, options) => keyboard({
        action: { case: 'press', value: { options: { ...pressOptions, keys: typeof keys === 'string' ? splitKeyCombination(keys) : [...keys] }, policy: policy || InputPolicy.FOREGROUND_PREFERRED } },
      }, options),
      refresh: options => findWindow(id, options),
      scroll: (point, scroll, scrollOptions, options) => unary(WindowService.method.scrollWindow, {
        options: scrollOptions,
        point: positionOf(point, local),
        scroll,
        window: { windowId: id },
      }, options),
      scrollMotion: (point, motion, scrollOptions, options) => serverStream(WindowService.method.scrollWindowWithMotion, {
        motion,
        options: scrollOptions,
        point: positionOf(point, local),
        window: { windowId: id },
      }, options),
      scrollStream: (begin, options) => openScrollStream(id, begin, options),
      scrollUntil: async (point, request, options = {}) => {
        const { onUpdate, until, ...operation } = options
        const call = await duplex(WindowService.method.scrollWindowUntil, operation)
        const condition = request.condition?.case === undefined ? { case: 'end' as const, value: {} } : request.condition
        await call.send({
          event: {
            case: 'begin',
            value: {
              ...request,
              awaitDecisions: until !== undefined,
              condition,
              // Omitted budget fields stay unset (0 / absent); the Runner applies its defaults.
              point: positionOf(point, local),
              window: { windowId: id },
            },
          },
        })
        for await (const response of call.responses) {
          const event = response.event
          if (event.case === 'completed')
            return event.value
          if (event.case !== 'update')
            continue
          await onUpdate?.(event.value)
          if (event.value.awaitingDecision)
            await call.send({ event: { case: 'decision', value: { stop: await until?.(event.value) ?? true } } })
        }
        throw new Error('ScrollUntil ended without a completion event')
      },
      scrollWith: async (steps, begin, options) => {
        const controller = await openScrollStream(id, begin, options)
        const completion = (async () => {
          for await (const response of controller.events) {
            if (response.event.case === 'completed')
              return response.event.value
          }
          throw new Error('StreamScroll ended without a completion event')
        })()
        const leaseMs = durationMilliseconds(begin.lease)
        for await (const step of steps) {
          const velocity = { deltaXPerSecond: step.velocityX ?? 0, deltaYPerSecond: step.velocityY ?? 0 }
          await controller.setVelocity(velocity)
          let remaining = step.holdMs ?? 100
          // Renew the lease while a step holds longer than half of it.
          while (remaining > 0) {
            const wait = Math.min(remaining, Math.max(leaseMs / 2, 1))
            await delay(wait, options?.signal)
            remaining -= wait
            if (remaining > 0)
              await controller.setVelocity(velocity)
          }
        }
        await controller.stop()
        return await completion
      },
      setFocus: async options => mutationResult(await unary(WindowService.method.focusWindow, { window: { windowId: id } }, options), 'FocusWindow'),
      setFrame,
      setPosition: (origin, options) => setFrame({ origin }, options),
      setSize: (size, options) => setFrame({ size }, options),
      setState,
      typeText: (text, typeOptions = {}, options) => keyboard({
        action: { case: 'typeText', value: { options: { ...typeOptions, policy: typeOptions.policy || InputPolicy.FOREGROUND_PREFERRED }, text } },
      }, options),
      unmaximize: options => setState(WindowStateTarget.NORMAL, options),
      unminimize: async (options) => {
        const result = await setState(beforeMinimize.get(id) ?? WindowStateTarget.NORMAL, options)
        beforeMinimize.delete(id)
        return result
      },
      window: metadata,
    }
  }

  return {
    accessibility: {
      focusText: (request, options) => unary(AccessibilityService.method.focusText, request, options),
    },
    applications: {
      activate: (request, options) => unary(ApplicationService.method.activateApplication, request, options),
    },
    captures: {
      image: async (capture, options = {}) => {
        const { signal, ...request } = options
        const response = await unary(CaptureService.method.getCaptureImage, { ...request, capture: captureRefOf(capture) }, { signal })
        if (!response.image)
          throw new AuvProtocolError('GetCaptureImageResponse omitted image')
        return response.image
      },
    },
    captureStreams: {
      close: (request, options) => unary(CaptureStreamService.method.closeCaptureStream, request, options),
      open: (request, options) => unary(CaptureStreamService.method.openCaptureStream, request, options),
      subscribeFrames: (request, options) => serverStream(CaptureStreamService.method.subscribeFrames, request, options),
      subscribeVideo: (request, options) => serverStream(CaptureStreamService.method.subscribeVideo, request, options),
    },
    displays: {
      capture: (selector, { maxStreamFrameAge, resolution, ...options } = {}) => unary(DisplayService.method.captureDisplay, { maxStreamFrameAge, resolution, selector }, options),
      captureRegion: (region, selector, { resolution, ...options } = {}) => unary(DisplayService.method.captureDisplayRegion, { region, resolution, selector }, options),
      findText: (selector, query, options = {}) => {
        const { signal, ...request } = options
        return unary(DisplayService.method.findDisplayText, { ...request, query, selector }, { signal })
      },
      list: async options => (await unary(DisplayService.method.listDisplays, {}, options)).displays,
    },
    input: {
      click: (target, clickOptions, options) => unary(InputService.method.clickPoint, {
        options: clickOptions,
        position: positionOf(target, { case: 'screen', value: true }),
      }, options),
      createMouse: (request, options) => unary(InputService.method.createMouse, request, options),
      dragMouse: (request, options) => unary(InputService.method.dragMouse, request, options),
      holdKeys: (request, options) => unary(InputService.method.holdKeys, request, options),
      keyboard: (request, options) => unary(InputService.method.performKeyboardInputs, request, options),
      keyDown: (request, options) => unary(InputService.method.keyDown, request, options),
      keyUp: (request, options) => unary(InputService.method.keyUp, request, options),
      mouseDown: (request, options) => unary(InputService.method.mouseDown, request, options),
      mouseUp: (request, options) => unary(InputService.method.mouseUp, request, options),
      moveMouse: (request, options) => serverStream(InputService.method.moveMouse, request, options),
      pasteText: (text, options, operation) => unary(InputService.method.pasteText, { options, text }, operation),
      // The PressKey RPC was removed (2026-11-02 naming normalization). The
      // legacy shortcut string becomes one foreground PressKeys combination.
      pressKey: (key, options = {}) => unary(InputService.method.pressKeys, {
        options: { keys: splitKeyCombination(key), settle: options.settle },
        policy: InputPolicy.FOREGROUND_PREFERRED,
        target: { recipient: { case: 'foreground', value: true } },
      }, options),
      pressKeys: (request, options) => unary(InputService.method.pressKeys, request, options),
      removeMouse: (request, options) => unary(InputService.method.deleteMouse, request, options),
      streamMouseMotion: options => duplex(InputService.method.streamMouseMotion, options),
      typeText: (text, options, operation) => unary(InputService.method.typeText, { options, text }, operation),
    },
    macos: {
      media: {
        nextTrack: options => unary(MediaService.method.skipToNextTrack, {}, options),
        nowPlaying: options => unary(MediaService.method.getNowPlaying, {}, options),
        pause: options => unary(MediaService.method.pauseMedia, {}, options),
        play: options => unary(MediaService.method.playMedia, {}, options),
        previousTrack: options => unary(MediaService.method.skipToPreviousTrack, {}, options),
        togglePlayPause: options => unary(MediaService.method.toggleMediaPlayback, {}, options),
      },
      permissions: {
        probe: options => unary(PermissionService.method.probePermissions, {}, options),
      },
    },
    overlay: {
      async remove(options) {
        await unary(OverlayService.method.removeOverlay, {}, options)
      },
      async show(request, options) {
        await unary(OverlayService.method.showOverlay, request, options)
      },
    },
    recognizeText: (source, options = {}) => {
      const { signal, ...request } = options
      const value = typeof source === 'object' && 'frame' in source
        ? { case: 'image' as const, value: source.frame }
        : { case: 'captureRef' as const, value: captureRefOf(source) }
      return unary(TextService.method.recognizeText, { ...request, source: value }, { signal })
    },
    windows: {
      from: target => window(windowOf(target)),
      get: async (target, options) => window(await findWindow(windowOf(target).ref?.windowId, options)),
      list: async ({ signal, ...request } = {}) => (await unary(WindowService.method.listWindows, request, { signal })).windows.map(window),
      resolve: async (selector, options) => {
        const response = await unary(WindowService.method.resolveWindow, { selector: windowSelectorOf(selector) }, options)
        if (!response.window)
          throw new AuvProtocolError('ResolveWindowResponse omitted window')
        return window(response.window)
      },
    },
  }
}

/**
 * Splits a key combination such as `cmd+a` into its keys. A `+` separates
 * keys only when another character follows, so `cmd++` is Command and the
 * plus key. Matches Rust's `split_key_combination`.
 */
export function splitKeyCombination(combination: string): string[] {
  return combination.split(/\+(?=.)/).map(key => key.trim()).filter(key => key.length > 0)
}

function captureRefOf(target: CaptureTarget): Init<typeof CaptureRefSchema> {
  if (typeof target === 'string')
    return { captureId: target }
  if ('captureId' in target)
    return { captureId: target.captureId }
  if (!target.ref)
    throw new TypeError('CapturedFrame has no capture reference; pass a frame returned by the Runner')
  return { captureId: target.ref.captureId }
}

function combineSignals(first?: AbortSignal, second?: AbortSignal): AbortSignal | undefined {
  if (first === undefined)
    return second
  if (second === undefined)
    return first
  return AbortSignal.any([first, second])
}

async function delay(ms: number, signal?: AbortSignal): Promise<void> {
  signal?.throwIfAborted()
  await new Promise<void>((resolve, reject) => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const abort = () => {
      clearTimeout(timer)
      reject(signal?.reason)
    }
    timer = setTimeout(() => {
      signal?.removeEventListener('abort', abort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', abort, { once: true })
  })
}

function durationMilliseconds(duration: ScrollStreamBegin['lease']): number {
  if (!duration)
    return 0
  if (typeof duration === 'number')
    return duration
  return Number(duration.seconds ?? 0n) * 1000 + (duration.nanos ?? 0) / 1_000_000
}

function isWindowClient(target: Exclude<WindowTarget, string>): target is WindowClient {
  return 'window' in target && typeof target.capture === 'function'
}

/** Encodes a `PointTarget`; a plain `{ x, y }` takes the caller's default space. */
function positionOf(target: PointTarget, plain: CoordinateSpaceInit): Init<typeof PositionSchema> {
  if ('coordinateSpace' in target && target.coordinateSpace?.case !== undefined)
    return target
  if ('bounds' in target) {
    const bounds = target.bounds
    if (!bounds)
      throw new TypeError('point target has no bounds')
    const { height = 0, width = 0, x = 0, y = 0 } = bounds
    return { coordinateSpace: { case: 'screen', value: true }, ...center({ height, width, x, y }) }
  }
  if (!('x' in target) || !('y' in target) || target.x === undefined || target.y === undefined)
    throw new TypeError('point target needs a coordinateSpace, bounds, or x and y')
  return { coordinateSpace: plain, x: target.x, y: target.y }
}

/** `Window` metadata for any window target; IDs and refs carry only the reference. */
function windowOf(target: WindowTarget): Window {
  if (typeof target === 'string')
    return create(WindowSchema, { ref: { windowId: target } })
  if (isWindowClient(target))
    return target.window
  if ('windowId' in target)
    return create(WindowSchema, { ref: { windowId: target.windowId } })
  return target
}

function windowSelectorOf(selector: Init<typeof WindowSelectorSchema> | WindowQuery): Init<typeof WindowSelectorSchema> {
  if ('application' in selector || 'window' in selector || '$typeName' in selector)
    return selector as Init<typeof WindowSelectorSchema>
  const query = selector as WindowQuery
  const applications = [
    query.applicationId === undefined ? undefined : { case: 'applicationId' as const, value: query.applicationId },
    query.appName === undefined ? undefined : { case: 'applicationName' as const, value: query.appName },
    query.pid === undefined ? undefined : { case: 'processId' as const, value: query.pid },
    query.frontmost ? { case: 'frontmostApplication' as const, value: true } : undefined,
  ].filter(value => value !== undefined)
  const windows = [
    query.title === undefined ? undefined : { case: 'titleExact' as const, value: query.title },
    query.titleContains === undefined ? undefined : { case: 'titleContains' as const, value: query.titleContains },
  ].filter(value => value !== undefined)
  if (applications.length > 1)
    throw new TypeError('WindowQuery takes one of applicationId, appName, pid and frontmost')
  if (windows.length > 1)
    throw new TypeError('WindowQuery takes one of title and titleContains')
  return {
    application: applications[0] ?? { case: 'frontmostApplication', value: true },
    window: windows[0] ?? { case: 'mainVisible', value: true },
  }
}
