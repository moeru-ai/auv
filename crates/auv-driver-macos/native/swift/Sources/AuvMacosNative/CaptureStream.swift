import Accelerate
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

// Resident ScreenCaptureKit window streams for the Runner's capture streams.
//
// Each stream pushes frame metadata into Rust (`native_capture_stream_*`) from
// the SCK sample queue. Pixels stay in the IOSurface-backed `CVPixelBuffer`
// SCK handed out: the buffer is retained behind an integer handle until Rust
// releases it, and CPU RGBA is produced only by `copy_stream_frame_rgba`.
// Measured basis (Apple M5 Max, macOS 26.3): a reference costs under 1 us,
// CPU bytes 0.23 ms memcpy for a 1080p window (macos-scstream-videotoolbox
// probe, local branch `agent/macos-scstream-probe`).

private func nowUptimeNs() -> Int64 {
  Int64(clock_gettime_nsec_np(CLOCK_UPTIME_RAW))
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
    lock.withLock {
      next += 1
      frames[next] = frame
      return next
    }
  }

  func get(_ handle: UInt64) -> RetainedFrame? {
    lock.withLock { frames[handle] }
  }

  func release(_ handle: UInt64) {
    lock.withLock { _ = frames.removeValue(forKey: handle) }
  }
}

@available(macOS 14.0, *)
private final class WindowStream: NSObject, SCStreamOutput, SCStreamDelegate {
  let id: UInt64
  private var stream: SCStream?
  private let queue: DispatchQueue
  private var sequence: UInt64 = 0

  init(id: UInt64) {
    self.id = id
    queue = DispatchQueue(label: "auv.capture-stream.\(id)", qos: .userInteractive)
  }

  func prepare(filter: SCContentFilter, configuration: SCStreamConfiguration) -> Error? {
    let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
    do {
      try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    } catch {
      return error
    }
    self.stream = stream
    return nil
  }

  func start() -> Error? {
    guard let stream else {
      return NSError(domain: "AuvMacosNative.CaptureStream", code: 2, userInfo: [NSLocalizedDescriptionKey: "SCStream was not prepared"])
    }
    let semaphore = DispatchSemaphore(value: 0)
    var startError: Error?
    stream.startCapture { error in
      startError = error
      semaphore.signal()
    }
    if semaphore.wait(timeout: .now() + .seconds(10)) == .timedOut {
      return NSError(domain: "AuvMacosNative.CaptureStream", code: 1, userInfo: [NSLocalizedDescriptionKey: "SCStream start timed out after 10s"])
    }
    return startError
  }

  func stop() -> Error? {
    guard let stream else { return nil }
    self.stream = nil
    let semaphore = DispatchSemaphore(value: 0)
    var stopError: Error?
    stream.stopCapture { error in
      stopError = error
      semaphore.signal()
    }
    _ = semaphore.wait(timeout: .now() + .seconds(5))
    // NOTICE(capture-stream-stop-drain): `stopCapture` completes before the
    // sample queue has necessarily run its last callback. Draining the queue
    // here keeps the "no sink calls after stop" contract of `CaptureStream`.
    queue.sync {}
    return stopError
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
    let arrival = nowUptimeNs()
    guard type == .screen else { return }
    var status = SCFrameStatus.complete
    var contentRect = CGRect.zero
    var scaleFactor: CGFloat = 0
    if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
      let info = attachments.first
    {
      if let raw = info[.status] as? Int, let value = SCFrameStatus(rawValue: raw) { status = value }
      if let rectDictionary = info[.contentRect] {
        contentRect = CGRect(dictionaryRepresentation: rectDictionary as! CFDictionary) ?? .zero
      }
      scaleFactor = (info[.scaleFactor] as? CGFloat) ?? 0
    }
    switch status {
    case .complete:
      guard let buffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
      let content = contentPixelRect(buffer: buffer, contentRect: contentRect, scaleFactor: scaleFactor)
      let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
      // PTS is on the host time clock (`mach_absolute_time`); in ns it is the
      // CLOCK_UPTIME_RAW domain the arrival time uses.
      let source = pts.isValid ? CMTimeConvertScale(pts, timescale: 1_000_000_000, method: .roundHalfAwayFromZero).value : -1
      sequence += 1
      let handle = RetainedFrames.shared.retain(RetainedFrame(buffer: buffer, content: content))
      native_capture_stream_frame(
        id, handle, arrival, source, sequence,
        UInt32(content.width), UInt32(content.height))
    case .idle:
      native_capture_stream_unchanged(id, arrival)
    case .blank, .suspended:
      native_capture_stream_interrupted(id, false, "ScreenCaptureKit reported the window \(status == .blank ? "blank" : "suspended")".intoRustString())
    case .stopped:
      native_capture_stream_interrupted(id, true, "ScreenCaptureKit stopped the stream".intoRustString())
    case .started:
      break
    @unknown default:
      break
    }
  }

  func stream(_ stream: SCStream, didStopWithError error: Error) {
    native_capture_stream_interrupted(id, true, "ScreenCaptureKit stopped the stream: \(error)".intoRustString())
  }
}

/// The window content inside the output buffer, in pixels. Measured on macOS
/// 26: `SCStreamFrameInfo.contentRect` is in output points (pixels /
/// `scaleFactor`) anchored at the buffer's top-left; a resized window is
/// scaled into the configured size instead of filling it.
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

private final class WindowStreams {
  static let shared = WindowStreams()
  private let lock = NSLock()
  private var streams: [UInt64: AnyObject] = [:]

  func insert(_ id: UInt64, _ stream: AnyObject) {
    lock.withLock { streams[id] = stream }
  }

  func get(_ id: UInt64) -> AnyObject? {
    lock.withLock { streams[id] }
  }

  func remove(_ id: UInt64) -> AnyObject? {
    lock.withLock { streams.removeValue(forKey: id) }
  }
}

private func streamOpenError(_ message: String, _ recovery: String) -> NativeStreamOpenResponse {
  NativeStreamOpenResponse(
    pixel_width: 0, pixel_height: 0, window_x: 0, window_y: 0, window_width: 0, window_height: 0,
    error_message: message.intoRustString(), recovery_hint: recovery.intoRustString())
}

func prepare_window_stream(request: NativeStreamOpenRequest) -> NativeStreamOpenResponse {
  guard #available(macOS 14.0, *) else {
    return streamOpenError("capture streams require macOS 14.0 or newer", "use a supported macOS version")
  }
  let windowID = UInt32(max(request.window_id, 0))
  let semaphore = DispatchSemaphore(value: 0)
  var foundWindow: SCWindow?
  var lookupError: Error?
  // NOTICE(capture-stream-open-cost): `SCShareableContent` is the 249 ms part
  // of today's 293 ms one-shot capture (macOS probe §3). A stream pays it once
  // at open instead of on every capture.
  SCShareableContent.getWithCompletionHandler { content, error in
    lookupError = error
    foundWindow = content?.windows.first { $0.windowID == windowID }
    semaphore.signal()
  }
  if semaphore.wait(timeout: .now() + .seconds(10)) == .timedOut {
    return streamOpenError("ScreenCaptureKit content lookup timed out after 10s", "verify Screen Recording permission and retry")
  }
  if let lookupError {
    return streamOpenError("ScreenCaptureKit content lookup failed: \(lookupError)", "verify Screen Recording permission and retry")
  }
  guard let window = foundWindow else {
    return streamOpenError("window \(windowID) not found", "resolve the window again and retry")
  }
  let filter = SCContentFilter(desktopIndependentWindow: window)
  let scale = request.logical ? 1.0 : CGFloat(SCShareableContent.info(for: filter).pointPixelScale)
  let configuration = SCStreamConfiguration()
  configuration.width = max(1, Int((window.frame.width * scale).rounded()))
  configuration.height = max(1, Int((window.frame.height * scale).rounded()))
  configuration.pixelFormat = kCVPixelFormatType_32BGRA
  configuration.colorSpaceName = CGColorSpace.sRGB
  configuration.showsCursor = false
  configuration.capturesAudio = false
  configuration.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(request.max_fps, 1)))
  // NOTICE(capture-stream-queue-depth): SCK recycles a small IOSurface pool
  // (queueDepth 5 showed 2-3 distinct surfaces in the macOS probe §6). Rust
  // holds the newest frame plus frames in use by consumers, so the pool is
  // sized above the default to keep SCK from stalling on retained surfaces.
  configuration.queueDepth = Int(min(max(request.queue_depth, 3), 8))

  let stream = WindowStream(id: request.stream_id)
  if let error = stream.prepare(filter: filter, configuration: configuration) {
    return streamOpenError("ScreenCaptureKit stream preparation failed: \(error)", "verify the window is capturable and retry")
  }
  WindowStreams.shared.insert(request.stream_id, stream)
  return NativeStreamOpenResponse(
    pixel_width: Int64(configuration.width), pixel_height: Int64(configuration.height),
    window_x: Double(window.frame.minX), window_y: Double(window.frame.minY),
    window_width: Double(window.frame.width), window_height: Double(window.frame.height),
    error_message: nil, recovery_hint: nil)
}

// Rust installs its callback context after preparation and before activation.
func start_capture_stream(stream_id: UInt64) -> NativeActionResponse {
  guard #available(macOS 14.0, *), let stream = WindowStreams.shared.get(stream_id) as? WindowStream else {
    return nativeActionError("capture stream was not prepared", "prepare a window stream before starting it")
  }
  if let error = stream.start() {
    return nativeActionError("ScreenCaptureKit stream start failed: \(error)", "verify the window is capturable and retry")
  }
  return nativeActionOk()
}

func stop_capture_stream(stream_id: UInt64) -> NativeActionResponse {
  guard #available(macOS 14.0, *), let stream = WindowStreams.shared.remove(stream_id) as? WindowStream else {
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
  CVPixelBufferLockBaseAddress(buffer, .readOnly)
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
