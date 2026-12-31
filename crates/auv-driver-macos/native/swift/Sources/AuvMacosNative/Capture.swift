import CoreGraphics
import CoreImage
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

private func emptyImageCaptureResponse(
  message: String,
  recovery: String
) -> NativeImageCaptureResponse {
  NativeImageCaptureResponse(
    image_width: 0,
    image_height: 0,
    window_x: 0,
    window_y: 0,
    window_width: 0,
    window_height: 0,
    rgba_bytes: RustVec<UInt8>(),
    error_message: message.intoRustString(),
    recovery_hint: recovery.intoRustString()
  )
}

func capture_window_image(request: NativeWindowCaptureRequest) -> NativeImageCaptureResponse {
  captureImage(id: UInt32(max(request.window_id, 0)), window: true, logical: request.logical)
}

func capture_display_image(display_id: UInt32, logical: Bool) -> NativeImageCaptureResponse {
  captureImage(id: display_id, window: false, logical: logical)
}

private func captureImage(id: UInt32, window: Bool, logical: Bool) -> NativeImageCaptureResponse {
  let kind = window ? "window" : "display"
  var capturedImage: CGImage?
  var capturedFrame = CGRect.zero
  var captureError: Error?
  let status = captureSample(id: id, window: window, logical: logical) { image, frame, error in
    capturedImage = image
    capturedFrame = frame
    captureError = error
  }
  if status == .timedOut {
    return emptyImageCaptureResponse(
      message: "ScreenCaptureKit \(kind) capture timed out after 10s",
      recovery: "verify Screen Recording permission and retry"
    )
  }
  if let captureError {
    return emptyImageCaptureResponse(
      message: "ScreenCaptureKit \(kind) capture failed: \(captureError)",
      recovery: "verify the target \(kind) is capturable and retry"
    )
  }
  guard let image = capturedImage else {
    return emptyImageCaptureResponse(
      message: "ScreenCaptureKit returned no \(kind) image",
      recovery: "retry capture or use a fallback capture method"
    )
  }
  guard let rgba = nativeRgbaBytes(from: image) else {
    return emptyImageCaptureResponse(
      message: "failed to extract RGBA bytes from captured \(kind)",
      recovery: "retry capture or use a fallback capture method"
    )
  }
  return NativeImageCaptureResponse(
    image_width: Int64(image.width),
    image_height: Int64(image.height),
    window_x: Double(capturedFrame.minX),
    window_y: Double(capturedFrame.minY),
    window_width: Double(capturedFrame.width),
    window_height: Double(capturedFrame.height),
    rgba_bytes: nativeByteVec(rgba),
    error_message: nil,
    recovery_hint: nil
  )
}

// Capture clean underlying pixels while the caller's overlay stays visible.
// Exclusion belongs to the content filter; NSWindow sharingType is not relied on.
func capture_display_without_self(display_id: UInt32) -> NativeImageCaptureResponse {
  guard #available(macOS 14.0, *) else {
    return emptyImageCaptureResponse(message: "display capture exclusion requires macOS 14.0 or newer", recovery: "use a supported macOS version")
  }
  let semaphore = DispatchSemaphore(value: 0)
  var capturedImage: CGImage?
  var capturedFrame = CGRect.zero
  var captureError: Error?
  SCShareableContent.getWithCompletionHandler { content, error in
    if let error { captureError = error; semaphore.signal(); return }
    guard let content, let display = content.displays.first(where: { $0.displayID == display_id }) else {
      captureError = NSError(domain: "AuvMacosNative.Capture", code: 1, userInfo: [NSLocalizedDescriptionKey: "display \(display_id) not found"])
      semaphore.signal()
      return
    }
    capturedFrame = display.frame
    // All windows owned by this process, not just currently known layer ids.
    let excluded = content.windows.filter { $0.owningApplication?.processID == ProcessInfo.processInfo.processIdentifier }
    let filter = SCContentFilter(display: display, excludingWindows: excluded)
    let config = captureConfiguration(
      width: filter.contentRect.width * CGFloat(filter.pointPixelScale),
      height: filter.contentRect.height * CGFloat(filter.pointPixelScale))
    SCScreenshotManager.captureSampleBuffer(contentFilter: filter, configuration: config) { sampleBuffer, error in
      captureError = error
      if let sampleBuffer { capturedImage = nativeImageFromSampleBuffer(sampleBuffer) }
      semaphore.signal()
    }
  }
  guard semaphore.wait(timeout: .now() + .seconds(10)) == .success else {
    return emptyImageCaptureResponse(message: "ScreenCaptureKit display capture timed out after 10s", recovery: "verify Screen Recording permission and retry")
  }
  if let captureError {
    return emptyImageCaptureResponse(message: "ScreenCaptureKit display capture failed: \(captureError)", recovery: "verify Screen Recording permission and retry")
  }
  guard let image = capturedImage, let rgba = nativeRgbaBytes(from: image) else {
    return emptyImageCaptureResponse(message: "ScreenCaptureKit returned no display image", recovery: "verify Screen Recording permission and retry")
  }
  return NativeImageCaptureResponse(
    image_width: Int64(image.width),
    image_height: Int64(image.height),
    window_x: Double(capturedFrame.minX),
    window_y: Double(capturedFrame.minY),
    window_width: Double(capturedFrame.width),
    window_height: Double(capturedFrame.height),
    rgba_bytes: nativeByteVec(rgba),
    error_message: nil,
    recovery_hint: nil
  )
}

/// The BGRA/sRGB output every AUV capture uses, without the pointer, at
/// `width`x`height` output pixels (rounded, at least 1).
@available(macOS 14.0, *)
func captureConfiguration(width: CGFloat, height: CGFloat) -> SCStreamConfiguration {
  let configuration = SCStreamConfiguration()
  configuration.width = max(1, Int(width.rounded()))
  configuration.height = max(1, Int(height.rounded()))
  configuration.pixelFormat = kCVPixelFormatType_32BGRA
  configuration.colorSpaceName = CGColorSpace.sRGB
  configuration.showsCursor = false
  return configuration
}

/// A ScreenCaptureKit capture target: the resolved window or display frame in
/// global points, its content filter, and a BGRA/sRGB configuration sized to
/// it in output pixels.
///
/// One-shot screenshots and resident streams share this setup so both size
/// and filter a target the same way. Callers add mode-specific settings, such
/// as frame interval or queue depth, to `configuration` before use.
@available(macOS 14.0, *)
struct CaptureTarget {
  /// `SCWindow.frame` or `SCDisplay.frame`: global points, top-left origin.
  let frame: CGRect
  /// Backing pixels per point of the filtered content (`pointPixelScale`),
  /// also for a logical configuration.
  let pointPixelScale: CGFloat
  let filter: SCContentFilter
  let configuration: SCStreamConfiguration
}

@available(macOS 14.0, *)
enum CaptureTargetError: Error {
  /// `SCShareableContent` did not answer before the deadline.
  case lookupTimedOut
  case lookupFailed(Error)
  /// The lookup answered without the target, named as "window 42" or
  /// "display 1".
  case notFound(String)
}

/// Looks up `SCShareableContent` and picks one item of it. Blocks the calling
/// thread until the lookup answers or `deadline` passes.
@available(macOS 14.0, *)
private func lookupShareableContent<Item>(
  deadline: DispatchTime,
  _ pick: @escaping (SCShareableContent) -> Item?
) -> Result<Item?, CaptureTargetError> {
  let semaphore = DispatchSemaphore(value: 0)
  var found: Item?
  var lookupError: Error?
  SCShareableContent.getWithCompletionHandler { content, error in
    lookupError = error
    found = content.flatMap(pick)
    semaphore.signal()
  }
  if semaphore.wait(timeout: deadline) == .timedOut {
    return .failure(.lookupTimedOut)
  }
  if let lookupError {
    return .failure(.lookupFailed(lookupError))
  }
  return .success(found)
}

/// Resolves `windowID` through `SCShareableContent` and builds its capture
/// target. Blocks the calling thread until the lookup answers or `deadline`
/// passes.
// TODO(window-capture-child-windows): `includeChildWindows` (macOS 14.2+) is
// not set here; setting it would change one-shot output (sheets, popovers,
// menus). Resident streams set it in `prepare_window_stream`. Set it here too
// once the owner decides one-shot captures should include child windows.
@available(macOS 14.0, *)
func resolveWindowCaptureTarget(
  windowID: UInt32,
  logical: Bool,
  deadline: DispatchTime
) -> Result<CaptureTarget, CaptureTargetError> {
  let window: SCWindow
  switch lookupShareableContent(deadline: deadline, { content in content.windows.first { $0.windowID == windowID } }) {
  case .failure(let error):
    return .failure(error)
  case .success(nil):
    return .failure(.notFound("window \(windowID)"))
  case .success(let found?):
    window = found
  }

  let filter = SCContentFilter(desktopIndependentWindow: window)
  // NOTICE(window-capture-pixel-scale): SCStreamConfiguration.width/height
  // are output pixels, while SCWindow.frame is in points. Passing points
  // captured Retina windows at 1x while display captures were 2x (measured
  // 2026-10-07). `pointPixelScale` (macOS 14+) is the backing scale of the
  // filtered content; see
  // https://developer.apple.com/documentation/screencapturekit/scshareablecontentinfo.
  let pointPixelScale = CGFloat(SCShareableContent.info(for: filter).pointPixelScale)
  let scale = logical ? 1.0 : pointPixelScale
  let configuration = captureConfiguration(width: window.frame.width * scale, height: window.frame.height * scale)
  return .success(CaptureTarget(frame: window.frame, pointPixelScale: pointPixelScale, filter: filter, configuration: configuration))
}

/// Resolves `displayID` through `SCShareableContent` and builds a capture
/// target of the whole display. Blocks the calling thread until the lookup
/// answers or `deadline` passes.
///
/// TODO(macos-display-stream-exclude-self): the filter excludes no windows,
/// as one-shot `display.capture` does not; `capture_display_without_self`
/// is the excluding path. Exclude AUV's own windows here once a consumer needs
/// overlay-free display frames.
@available(macOS 14.0, *)
func resolveDisplayCaptureTarget(
  displayID: UInt32,
  logical: Bool,
  deadline: DispatchTime
) -> Result<CaptureTarget, CaptureTargetError> {
  let display: SCDisplay
  switch lookupShareableContent(deadline: deadline, { content in content.displays.first { $0.displayID == displayID } }) {
  case .failure(let error):
    return .failure(error)
  case .success(nil):
    return .failure(.notFound("display \(displayID)"))
  case .success(let found?):
    display = found
  }

  let filter = SCContentFilter(display: display, excludingWindows: [])
  // NOTICE(window-capture-pixel-scale): as for windows, `display.frame` is in
  // points and the output size in pixels.
  let pointPixelScale = CGFloat(SCShareableContent.info(for: filter).pointPixelScale)
  let scale = logical ? 1.0 : pointPixelScale
  let configuration = captureConfiguration(width: display.frame.width * scale, height: display.frame.height * scale)
  return .success(CaptureTarget(frame: display.frame, pointPixelScale: pointPixelScale, filter: filter, configuration: configuration))
}

private func captureSample(
  id: UInt32,
  window: Bool,
  logical: Bool,
  completion: @escaping (CGImage?, CGRect, Error?) -> Void
) -> DispatchTimeoutResult {
  // NOTICE(window-capture-deadline): one 10s budget covers both the content
  // lookup and the screenshot, as it did before the lookup was shared.
  let deadline = DispatchTime.now() + .seconds(10)

  guard #available(macOS 14.0, *) else {
    completion(nil, .zero, NSError(
      domain: "AuvMacosNative.Capture",
      code: 3,
      userInfo: [NSLocalizedDescriptionKey: "ScreenCaptureKit screenshot capture requires macOS 14.0 or newer"]
    ))
    return .success
  }

  let target: CaptureTarget
  let result = window
    ? resolveWindowCaptureTarget(windowID: id, logical: logical, deadline: deadline)
    : resolveDisplayCaptureTarget(displayID: id, logical: logical, deadline: deadline)
  switch result {
  case .success(let resolved):
    target = resolved
  case .failure(.lookupTimedOut):
    return .timedOut
  case .failure(.lookupFailed(let error)):
    completion(nil, .zero, error)
    return .success
  case .failure(.notFound(let missing)):
    completion(nil, .zero, NSError(
      domain: "AuvMacosNative.Capture",
      code: 1,
      userInfo: [NSLocalizedDescriptionKey: "\(missing) not found"]
    ))
    return .success
  }

  let semaphore = DispatchSemaphore(value: 0)
  SCScreenshotManager.captureSampleBuffer(
    contentFilter: target.filter,
    configuration: target.configuration
  ) { sampleBuffer, captureError in
    if let captureError {
      completion(nil, .zero, captureError)
      semaphore.signal()
      return
    }
    guard
      let sampleBuffer,
      let image = nativeImageFromSampleBuffer(sampleBuffer)
    else {
      completion(nil, .zero, NSError(
        domain: "AuvMacosNative.Capture",
        code: 2,
        userInfo: [NSLocalizedDescriptionKey: "capture returned no image sample"]
      ))
      semaphore.signal()
      return
    }
    completion(image, target.frame, nil)
    semaphore.signal()
  }

  return semaphore.wait(timeout: deadline)
}

func nativeImageFromSampleBuffer(_ sampleBuffer: CMSampleBuffer) -> CGImage? {
  guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
    return nil
  }
  let ciImage = CIImage(cvPixelBuffer: pixelBuffer)
  return CIContext(options: nil).createCGImage(ciImage, from: ciImage.extent)
}

func nativeRgbaBytes(from image: CGImage) -> [UInt8]? {
  let width = image.width
  let height = image.height
  var bytes = [UInt8](repeating: 0, count: width * height * 4)
  guard
    let context = CGContext(
      data: &bytes,
      width: width,
      height: height,
      bitsPerComponent: 8,
      bytesPerRow: width * 4,
      space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    )
  else {
    return nil
  }
  context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
  return bytes
}

func nativeImageFromRgbaBytes(width: Int, height: Int, bytes: [UInt8]) -> CGImage? {
  guard width > 0, height > 0, bytes.count == width * height * 4 else {
    return nil
  }
  let data = Data(bytes)
  guard let provider = CGDataProvider(data: data as CFData) else {
    return nil
  }
  return CGImage(
    width: width,
    height: height,
    bitsPerComponent: 8,
    bitsPerPixel: 32,
    bytesPerRow: width * 4,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
    provider: provider,
    decode: nil,
    shouldInterpolate: false,
    intent: .defaultIntent
  )
}
