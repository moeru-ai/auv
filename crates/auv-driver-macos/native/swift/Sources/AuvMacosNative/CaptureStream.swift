import Accelerate
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

// Resident ScreenCaptureKit window and display streams behind
// `auv_driver_common::CaptureStream`. Both run through one `ContentStream`;
// only the content filter and the window-only settings differ.
//
// Each stream pushes frame metadata into Rust (`native_capture_stream_*`) from
// its SCK sample queue. Pixels stay in the IOSurface-backed `CVPixelBuffer`
// SCK handed out: the buffer is retained behind an integer handle until Rust
// releases it, and CPU RGBA is produced only by `copy_stream_frame_rgba`.
//
// Lifecycle: `prepare_capture_stream` resolves the window or display and
// builds the SCStream without starting it, Rust installs its callback
// context, then `start_capture_stream` activates capture. Static content may
// produce only one complete frame, so the context must exist before
// activation.

private func nowUptimeNs() -> Int64 {
  Int64(clock_gettime_nsec_np(CLOCK_UPTIME_RAW))
}

/// Converts a ScreenCaptureKit presentation timestamp to host nanoseconds, or
/// `-1` when the timestamp is absent or non-numeric.
///
/// Check `isNumeric` rather than `isValid`: `.indefinite` and infinite
/// `CMTime` values are valid in CoreMedia and convert to value `0`, which
/// Rust would treat as a real epoch timestamp instead of `None`.
func streamSourceTimeNs(_ pts: CMTime) -> Int64 {
  guard pts.isNumeric else { return -1 }
  let converted = CMTimeConvertScale(pts, timescale: 1_000_000_000, method: .roundHalfAwayFromZero)
  return converted.isNumeric ? converted.value : -1
}

private func streamError(_ code: Int, _ message: String) -> NSError {
  NSError(domain: "AuvMacosNative.CaptureStream", code: code, userInfo: [NSLocalizedDescriptionKey: message])
}

/// One retained frame: the pixel buffer and the content rect inside it, in
/// pixels.
struct RetainedFrame {
  let buffer: CVPixelBuffer
  let content: CGRect
}

/// Frames Rust still holds, by handle.
final class RetainedFrames {
  static let shared = RetainedFrames()
  private let lock = NSLock()
  private var frames: [UInt64: RetainedFrame] = [:]
  private var next: UInt64 = 0

  func retain(_ frame: RetainedFrame) -> UInt64 {
    lock.lock()
    defer { lock.unlock() }
    next += 1
    frames[next] = frame
    return next
  }

  func get(_ handle: UInt64) -> RetainedFrame? {
    lock.lock()
    defer { lock.unlock() }
    return frames[handle]
  }

  func release(_ handle: UInt64) {
    lock.lock()
    defer { lock.unlock() }
    frames.removeValue(forKey: handle)
  }
}

@available(macOS 14.0, *)
private final class ContentStream: NSObject, SCStreamOutput, SCStreamDelegate {
  private static let queueKey = DispatchSpecificKey<UInt64>()

  let id: UInt64
  /// "window" or "display", for interruption reasons.
  private let targetNoun: String
  /// Whether the output follows the content size (`followWindowSize`). Only
  /// window streams do; see TODO(macos-display-stream-mode-change) in
  /// `native/capture_stream.rs`.
  private let followsContentSize: Bool
  /// Configured output pixels per point (1 for a logical stream) over the
  /// content's backing pixels per point. `contentScale` counts output pixels
  /// per backing pixel, so a logical stream on a 2x display reports 0.5.
  private let outputPerBackingPixel: CGFloat
  private let queue: DispatchQueue
  private var stream: SCStream?
  /// Set once SCK ended the stream on its own (`didStopWithError`, a
  /// `.stopped` frame status), from whichever queue reported it; `stop()`
  /// reads it on the caller's thread.
  private let endedLock = NSLock()
  private var endedBySystem = false

  private var ended: Bool {
    endedLock.lock()
    defer { endedLock.unlock() }
    return endedBySystem
  }

  private func markEnded() {
    endedLock.lock()
    defer { endedLock.unlock() }
    endedBySystem = true
  }
  /// Sample-queue state.
  private var sequence: UInt64 = 0
  private var stopped = false
  /// The configuration the stream runs with; resizes update it in place.
  private var configuration: SCStreamConfiguration?
  /// A scheduled output resize and the pixel size it applies.
  private var resize: (work: DispatchWorkItem, width: Int, height: Int)?

  init(id: UInt64, targetNoun: String, followsContentSize: Bool, outputPerBackingPixel: CGFloat) {
    self.id = id
    self.targetNoun = targetNoun
    self.followsContentSize = followsContentSize
    self.outputPerBackingPixel = outputPerBackingPixel
    queue = DispatchQueue(label: "auv.capture-stream.\(id)", qos: .userInteractive)
    queue.setSpecific(key: Self.queueKey, value: id)
  }

  func prepare(filter: SCContentFilter, configuration: SCStreamConfiguration) -> Error? {
    let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
    do {
      try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    } catch {
      return error
    }
    self.stream = stream
    self.configuration = configuration
    return nil
  }

  func start() -> Error? {
    guard let stream else {
      return streamError(2, "SCStream was not prepared")
    }
    let semaphore = DispatchSemaphore(value: 0)
    var startError: Error?
    stream.startCapture { error in
      startError = error
      semaphore.signal()
    }
    if semaphore.wait(timeout: .now() + .seconds(10)) == .timedOut {
      return streamError(1, "SCStream start timed out after 10s")
    }
    return startError
  }

  func stop() -> Error? {
    guard let stream else { return nil }
    self.stream = nil
    // A sink that stops its own stream from a callback would wait on the
    // queue it runs on. `FrameSink` forbids this; stop without draining
    // instead of deadlocking.
    if DispatchQueue.getSpecific(key: Self.queueKey) == id {
      stopped = true
      resize?.work.cancel()
      resize = nil
      stream.stopCapture { _ in }
      return streamError(4, "capture stream \(id) was stopped from its own frame callback; stopped without draining")
    }
    // A stream SCK already ended (owning process exited, `didStopWithError`) has
    // nothing left to stop: `stopCapture` on it fails, or never completes.
    // Stopping it is a quiet no-op apart from the drain below.
    let alreadyEnded = ended
    let semaphore = DispatchSemaphore(value: 0)
    var stopError: Error?
    if alreadyEnded {
      semaphore.signal()
    } else {
      stream.stopCapture { error in
        stopError = error
        semaphore.signal()
      }
    }
    let waited = semaphore.wait(timeout: .now() + .seconds(5))
    // NOTICE(capture-stream-stop-drain): `stopCapture` completes before the
    // sample queue has necessarily run its last callback. Draining the queue
    // here keeps the "no sink calls after stop" contract of `CaptureStream`;
    // `stopped` drops any sample SCK still enqueues afterwards.
    queue.sync {
      stopped = true
      resize?.work.cancel()
      resize = nil
    }
    if waited == .timedOut {
      // SCK may end the stream while `stopCapture` is in flight; that stop
      // then fails or hangs for the same reason and is not an error either.
      return ended ? nil : streamError(3, "SCStream stop did not complete within 5s")
    }
    return ended ? nil : stopError
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
    let arrival = nowUptimeNs()
    guard type == .screen, !stopped else { return }
    var status = SCFrameStatus.complete
    var contentRect = CGRect.zero
    var scaleFactor: CGFloat = 0
    var contentScale: CGFloat = 1
    if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
      let info = attachments.first
    {
      if let raw = info[.status] as? Int, let value = SCFrameStatus(rawValue: raw) { status = value }
      if let rectDictionary = info[.contentRect] as? NSDictionary {
        contentRect = CGRect(dictionaryRepresentation: rectDictionary as CFDictionary) ?? .zero
      }
      scaleFactor = (info[.scaleFactor] as? CGFloat) ?? 0
      if let value = info[.contentScale] as? CGFloat, value > 0 { contentScale = value }
    }
    switch status {
    case .complete:
      guard let buffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
      let content = contentPixelRect(buffer: buffer, contentRect: contentRect, scaleFactor: scaleFactor)
      if followsContentSize {
        followWindowSize(stream, content: content, contentScale: contentScale)
      }
      let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
      // PTS is on the host time clock (`mach_absolute_time`); in ns it is the
      // CLOCK_UPTIME_RAW domain the arrival time uses.
      let source = streamSourceTimeNs(pts)
      sequence += 1
      let handle = RetainedFrames.shared.retain(RetainedFrame(buffer: buffer, content: content))
      native_capture_stream_frame(NativeStreamFrame(
        stream_id: id, frame_handle: handle, arrival_ns: arrival, source_ns: source, sequence: sequence,
        width: UInt32(content.width), height: UInt32(content.height), content_scale: Double(contentScale)))
    // TODO(macos-closed-window-stream): a closed window is never reported as lost. Checked live on
    // macOS 26 while the owning process keeps running: ScreenCaptureKit reports `.idle` for about
    // 0.4 s after `close()` and then `.suspended`, the same as a minimized window, so the stream
    // reports it as interrupted. No public signal tested separates closed from other hidden states:
    // `SCShareableContent(onScreenWindowsOnly: false)` keeps listing closed windows; on-screen
    // `CGWindowListCopyWindowInfo` drops minimized and hidden-app windows too; the AX window list
    // drops closed windows but also every window on a non-current Space. Telling them apart needs
    // a Space lookup through private APIs; deferred until the owner approves that slice.
    case .idle:
      native_capture_stream_unchanged(id, arrival)
    // TODO(macos-display-stream-gone): for a display, `.blank` and
    // `.suspended` (a sleeping or mirrored display) are reported as a
    // suspension too, and a disconnected display is expected to end the
    // stream through `didStopWithError` (lost), as for a window. Neither is
    // checked live: the slice ran on one Mac with one display that was not
    // put to sleep. Check them with a second display or a display-sleep run.
    case .blank, .suspended:
      native_capture_stream_interrupted(id, false, "ScreenCaptureKit reported the \(targetNoun) \(status == .blank ? "blank" : "suspended")".intoRustString())
    case .stopped:
      markEnded()
      native_capture_stream_interrupted(id, true, "ScreenCaptureKit stopped the stream".intoRustString())
    case .started:
      break
    @unknown default:
      break
    }
  }

  /// Resizes the output to the window's size in output pixels once the size
  /// settles.
  ///
  /// SCK keeps the configured output size: a grown window is shrunk into it
  /// (`contentScale` < 1) and a shrunk one leaves the buffer partly empty.
  /// OBS reconfigures on every content size change
  /// (`plugins/mac-capture/mac-sck-common.m`); a live drag changes the size
  /// every frame, so this waits until it is stable for `settle`.
  private func followWindowSize(_ stream: SCStream, content: CGRect, contentScale: CGFloat) {
    guard let configuration else { return }
    // Backing pixels of the whole window, at the configured output scale.
    let width = max(1, Int((content.width / contentScale * outputPerBackingPixel).rounded()))
    let height = max(1, Int((content.height / contentScale * outputPerBackingPixel).rounded()))
    // NOTICE(capture-stream-resize-tolerance): content rects round to whole
    // pixels; a 1 px difference is rounding, not a resize.
    if abs(width - configuration.width) <= 1, abs(height - configuration.height) <= 1 {
      resize?.work.cancel()
      resize = nil
      return
    }
    if let resize, resize.width == width, resize.height == height { return }
    resize?.work.cancel()
    let work = DispatchWorkItem { [weak self, weak stream] in
      guard let self, let stream, !self.stopped else { return }
      self.resize = nil
      configuration.width = width
      configuration.height = height
      // A failed update leaves the old size; frames stay correct because
      // they report `contentScale`, and the next size change retries.
      stream.updateConfiguration(configuration) { _ in }
    }
    resize = (work, width, height)
    // NOTICE(capture-stream-resize-settle): 150 ms is about nine frames at
    // 60 fps: long enough to skip the intermediate sizes of a drag, short
    // enough that a finished resize is at full resolution almost at once.
    queue.asyncAfter(deadline: .now() + .milliseconds(150), execute: work)
  }

  func stream(_ stream: SCStream, didStopWithError error: Error) {
    // NOTICE(capture-stream-stop-drain): SCK calls this delegate on its own
    // queue, which the drain in `stop()` does not cover. Hopping onto the
    // sample queue behind `stopped` keeps the "no sink calls after stop"
    // contract when SCK ends the stream while it is being stopped.
    markEnded()
    let reason = "ScreenCaptureKit stopped the stream: \(error)"
    queue.async { [weak self] in
      guard let self, !self.stopped else { return }
      native_capture_stream_interrupted(self.id, true, reason.intoRustString())
    }
  }
}

/// The window content inside the output buffer, in pixels. Measured on macOS
/// 26: `SCStreamFrameInfo.contentRect` is in output points (pixels /
/// `scaleFactor`) anchored at the buffer's top-left; a window larger than the
/// configured size is scaled into it (`contentScale` < 1) instead of filling
/// it.
private func contentPixelRect(buffer: CVPixelBuffer, contentRect: CGRect, scaleFactor: CGFloat) -> CGRect {
  let width = CGFloat(CVPixelBufferGetWidth(buffer))
  let height = CGFloat(CVPixelBufferGetHeight(buffer))
  let full = CGRect(x: 0, y: 0, width: width, height: height)
  guard contentRect.width > 0, scaleFactor > 0 else { return full }
  let rect = CGRect(
    x: contentRect.minX * scaleFactor, y: contentRect.minY * scaleFactor,
    width: contentRect.width * scaleFactor, height: contentRect.height * scaleFactor
  ).integral.intersection(full)
  return rect.isEmpty ? full : rect
}

/// Open streams by Rust stream id. Values are `ContentStream`s, typed as
/// `AnyObject` because the class is only available on macOS 14+.
private final class ContentStreams {
  static let shared = ContentStreams()
  private let lock = NSLock()
  private var streams: [UInt64: AnyObject] = [:]

  func insert(_ id: UInt64, _ stream: AnyObject) {
    lock.lock()
    defer { lock.unlock() }
    streams[id] = stream
  }

  func get(_ id: UInt64) -> AnyObject? {
    lock.lock()
    defer { lock.unlock() }
    return streams[id]
  }

  func remove(_ id: UInt64) -> AnyObject? {
    lock.lock()
    defer { lock.unlock() }
    return streams.removeValue(forKey: id)
  }
}

private func streamOpenError(_ message: String, _ recovery: String) -> NativeStreamOpenResponse {
  NativeStreamOpenResponse(
    pixel_width: 0, pixel_height: 0, frame_x: 0, frame_y: 0, frame_width: 0, frame_height: 0, point_pixel_scale: 0,
    error_message: message.intoRustString(), recovery_hint: recovery.intoRustString())
}

/// Resolves the window or display and builds its SCStream without starting
/// it.
func prepare_capture_stream(request: NativeStreamOpenRequest) -> NativeStreamOpenResponse {
  guard #available(macOS 14.0, *) else {
    return streamOpenError("capture streams require macOS 14.0 or newer", "use a supported macOS version")
  }
  let isWindow: Bool
  let targetNoun: String
  switch request.target {
  case .Window:
    isWindow = true
    targetNoun = "window"
  case .Display:
    isWindow = false
    targetNoun = "display"
  }
  guard request.target_id >= 0, request.target_id <= Int64(UInt32.max) else {
    return streamOpenError(
      "\(targetNoun) id \(request.target_id) is not a \(isWindow ? "CGWindowID" : "CGDirectDisplayID")",
      "resolve the \(targetNoun) again and retry")
  }
  // NOTICE(capture-stream-open-cost): the `SCShareableContent` lookup is most
  // of a one-shot window capture's cost. A stream pays it once at open
  // instead of on every capture.
  let id = UInt32(request.target_id)
  let deadline = DispatchTime.now() + .seconds(10)
  let resolved =
    isWindow
    ? resolveWindowCaptureTarget(windowID: id, logical: request.logical, deadline: deadline)
    : resolveDisplayCaptureTarget(displayID: id, logical: request.logical, deadline: deadline)
  let target: CaptureTarget
  switch resolved {
  case .success(let found):
    target = found
  case .failure(.lookupTimedOut):
    return streamOpenError("ScreenCaptureKit content lookup timed out after 10s", "verify Screen Recording permission and retry")
  case .failure(.lookupFailed(let error)):
    return streamOpenError("ScreenCaptureKit content lookup failed: \(error)", "verify Screen Recording permission and retry")
  case .failure(.notFound(let missing)):
    return streamOpenError("\(missing) not found", "resolve the \(targetNoun) again and retry")
  }

  let configuration = target.configuration
  configuration.capturesAudio = false
  // NOTICE(capture-stream-frame-interval): 0.9 of the frame interval, as OBS
  // (`plugins/mac-capture/mac-sck-video-capture.m`) and Sunshine
  // (`src/platform/macos/sc_capture.mm`) set it. An interval of exactly
  // 1/fps beats against WindowServer's delivery clock and drops frames that
  // arrive marginally early, so a 60 fps window delivered well below 60.
  let fps = Int32(min(max(request.max_fps, 1), 1000))
  configuration.minimumFrameInterval = CMTimeMultiplyByFloat64(CMTime(value: 1, timescale: fps), multiplier: 0.9)
  // NOTICE(capture-stream-queue-depth): WindowServer only renders into a
  // surface of this pool that nobody holds, and every retained frame pins
  // one. Rust passes the depth so it can account for the frames it holds;
  // see `WINDOW_STREAM_QUEUE_DEPTH` in `native/capture_stream.rs`.
  configuration.queueDepth = Int(min(max(request.queue_depth, 3), 8))
  // Owner decision (window streams only): include sheets, popovers and menus
  // of the window, as OBS does on macOS 14.2+ and as WGC
  // `IncludeSecondaryWindows` does on Windows. One-shot window captures keep
  // their output; see TODO(window-capture-child-windows) in `Capture.swift`.
  // A display filter shows every window on the display anyway.
  if isWindow, #available(macOS 14.2, *) {
    configuration.includeChildWindows = true
  }

  let outputScale = request.logical ? 1.0 : target.pointPixelScale
  let stream = ContentStream(
    id: request.stream_id, targetNoun: targetNoun, followsContentSize: isWindow,
    outputPerBackingPixel: target.pointPixelScale > 0 ? outputScale / target.pointPixelScale : 1)
  if let error = stream.prepare(filter: target.filter, configuration: configuration) {
    return streamOpenError("ScreenCaptureKit stream preparation failed: \(error)", "verify the \(targetNoun) is capturable and retry")
  }
  ContentStreams.shared.insert(request.stream_id, stream)
  let frame = target.frame
  return NativeStreamOpenResponse(
    pixel_width: Int64(configuration.width), pixel_height: Int64(configuration.height),
    frame_x: Double(frame.minX), frame_y: Double(frame.minY),
    frame_width: Double(frame.width), frame_height: Double(frame.height),
    point_pixel_scale: Double(target.pointPixelScale),
    error_message: nil, recovery_hint: nil)
}

/// Activates a prepared stream. Rust installs its callback context before
/// calling this.
func start_capture_stream(stream_id: UInt64) -> NativeActionResponse {
  guard #available(macOS 14.0, *), let stream = ContentStreams.shared.get(stream_id) as? ContentStream else {
    return nativeActionError("capture stream was not prepared", "prepare a capture stream before starting it")
  }
  if let error = stream.start() {
    return nativeActionError("ScreenCaptureKit stream start failed: \(error)", "verify the capture target is capturable and retry")
  }
  return nativeActionOk()
}

/// Stops a prepared or started stream and drains its sample queue. Unknown
/// ids are already stopped.
func stop_capture_stream(stream_id: UInt64) -> NativeActionResponse {
  guard #available(macOS 14.0, *), let stream = ContentStreams.shared.remove(stream_id) as? ContentStream else {
    return nativeActionOk()
  }
  if let error = stream.stop() {
    return nativeActionError("ScreenCaptureKit stream stop failed: \(error)", "the stream is released; reopen it if needed")
  }
  return nativeActionOk()
}

func release_stream_frame(handle: UInt64) {
  RetainedFrames.shared.release(handle)
}

/// Copies the content of a retained frame into `destination` as RGBA rows.
/// `capacity` must be at least content width * height * 4.
func copy_stream_frame_rgba(handle: UInt64, destination: UnsafeMutablePointer<UInt8>, capacity: UInt) -> Bool {
  guard let frame = RetainedFrames.shared.get(handle) else { return false }
  let width = Int(frame.content.width)
  let height = Int(frame.content.height)
  guard width > 0, height > 0, Int(capacity) >= width * height * 4 else { return false }
  let buffer = frame.buffer
  guard CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA else { return false }
  guard CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess else { return false }
  defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
  guard let base = CVPixelBufferGetBaseAddress(buffer) else { return false }
  let rowBytes = CVPixelBufferGetBytesPerRow(buffer)
  let origin = base.advanced(by: Int(frame.content.minY) * rowBytes + Int(frame.content.minX) * 4)
  var source = vImage_Buffer(data: origin, height: vImagePixelCount(height), width: vImagePixelCount(width), rowBytes: rowBytes)
  var target = vImage_Buffer(data: destination, height: vImagePixelCount(height), width: vImagePixelCount(width), rowBytes: width * 4)
  // BGRA -> RGBA. Both sides keep SCK's premultiplied alpha, as the one-shot
  // path's `premultipliedLast` context does.
  let map: [UInt8] = [2, 1, 0, 3]
  return vImagePermuteChannels_ARGB8888(&source, &target, map, vImage_Flags(kvImageNoFlags)) == kvImageNoError
}
