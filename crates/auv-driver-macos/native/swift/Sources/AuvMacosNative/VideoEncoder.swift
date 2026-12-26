import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

// VideoToolbox H.264 encoders for capture stream frames, behind
// `auv_driver_common::VideoEncoder` (`native/video_encoder.rs`).
//
// Frames go in as the IOSurface-backed `CVPixelBuffer` the capture stream
// retained (`RetainedFrames` in `CaptureStream.swift`), so no CPU copy happens
// on the way to the encoder. VideoToolbox retains the buffer until the frame
// is encoded, which pins one stream surface per in-flight frame (see
// NOTICE(capture-stream-queue-depth)).
//
// Encoded samples come back on VideoToolbox's output thread. The sample's
// AVCC bytes are handed to Rust in place, with the SPS and PPS of key
// samples in Annex B form; Rust writes the Annex B access unit in one copy
// (`native_video_encoder_output`).
//
// Session settings follow Sunshine's real-time encoder
// (`src/platform/macos/vt_encoder.mm`): hardware encoder required,
// low-latency rate control, `RealTime`, no frame reordering. OBS's recorder
// sets `RealTime=false` (`plugins/mac-videotoolbox/encoder.c`), which suits
// recording quality, not interactive viewing.

private final class StreamEncoder {
  let id: UInt64
  let session: VTCompressionSession

  init(id: UInt64, session: VTCompressionSession) {
    self.id = id
    self.session = session
  }

  func encode(buffer: CVPixelBuffer, ptsNs: Int64, submission: UInt64, forceKey: Bool) -> OSStatus {
    let properties: CFDictionary? = forceKey ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
    let id = self.id
    return VTCompressionSessionEncodeFrame(
      session, imageBuffer: buffer,
      presentationTimeStamp: CMTime(value: ptsNs, timescale: 1_000_000_000),
      duration: .invalid, frameProperties: properties, infoFlagsOut: nil
    ) { status, flags, sampleBuffer in
      let encoded = Int64(clock_gettime_nsec_np(CLOCK_UPTIME_RAW))
      if flags.contains(.frameDropped) {
        native_video_encoder_dropped(id, submission)
        return
      }
      guard status == noErr, let sampleBuffer else {
        native_video_encoder_failed(id, submission, "VideoToolbox encode failed with status \(status)".intoRustString())
        return
      }
      if let reason = deliverSample(sampleBuffer, encoderID: id, submission: submission, encodedNs: encoded) {
        native_video_encoder_failed(id, submission, reason.intoRustString())
      }
    }
  }

  /// Emits every pending frame and invalidates the session. Returns the
  /// status of completing the pending frames; the session is invalidated
  /// either way.
  func finish() -> OSStatus {
    let status = VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
    VTCompressionSessionInvalidate(session)
    return status
  }
}

private let annexBStartCode: [UInt8] = [0, 0, 0, 1]
/// A valid pointer for empty byte arrays: the bridge takes non-null pointers.
private let noBytes: [UInt8] = [0]

private func withBytes<Result>(_ bytes: [UInt8], _ body: (UnsafePointer<UInt8>, UInt) -> Result) -> Result {
  let source = bytes.isEmpty ? noBytes : bytes
  return source.withUnsafeBufferPointer { buffer in body(buffer.baseAddress!, UInt(bytes.count)) }
}

/// Hands one encoded sample to Rust. Returns a failure reason, or nil once
/// Rust took the sample.
private func deliverSample(_ sample: CMSampleBuffer, encoderID: UInt64, submission: UInt64, encodedNs: Int64) -> String? {
  guard let block = CMSampleBufferGetDataBuffer(sample), let format = CMSampleBufferGetFormatDescription(sample) else {
    return "VideoToolbox returned a sample without data or format"
  }
  var key = true
  if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]],
    let first = attachments.first, let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool
  {
    key = !notSync
  }
  // The SPS and PPS live in the format description, not in the sample; key
  // samples carry them in front so each key chunk decodes on its own
  // (WebCodecs without a `description`, a recording segment that starts
  // there).
  var parameterSets: [UInt8] = []
  var count = 0
  var nalLength: Int32 = 0
  guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
    format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
    parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLength) == noErr, nalLength > 0
  else { return "VideoToolbox sample format has no H.264 parameter sets" }
  if key {
    for index in 0..<count {
      var pointer: UnsafePointer<UInt8>?
      var size = 0
      guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        format, parameterSetIndex: index, parameterSetPointerOut: &pointer, parameterSetSizeOut: &size,
        parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let pointer
      else { return "VideoToolbox parameter set \(index) is unreadable" }
      parameterSets += annexBStartCode
      parameterSets += UnsafeBufferPointer(start: pointer, count: size)
    }
  }
  let header = NativeEncodedSample(
    encoder_id: encoderID, submission: submission, key: key, encoded_ns: encodedNs, nal_length_size: UInt32(nalLength))

  var contiguous = 0
  var total = 0
  var dataPointer: UnsafeMutablePointer<CChar>?
  guard CMBlockBufferGetDataPointer(
    block, atOffset: 0, lengthAtOffsetOut: &contiguous, totalLengthOut: &total, dataPointerOut: &dataPointer) == kCMBlockBufferNoErr,
    let dataPointer, total > 0
  else { return "VideoToolbox sample data is unreadable" }
  if contiguous == total {
    // The common case: one memory block, read in place.
    dataPointer.withMemoryRebound(to: UInt8.self, capacity: total) { data in
      withBytes(parameterSets) { sets, setsLength in
        native_video_encoder_output(header, sets, setsLength, data, UInt(total))
      }
    }
    return nil
  }
  // A fragmented block buffer: gather it once.
  var gathered = [UInt8](repeating: 0, count: total)
  let copied = gathered.withUnsafeMutableBytes { CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: total, destination: $0.baseAddress!) }
  guard copied == kCMBlockBufferNoErr else { return "VideoToolbox sample data could not be copied (status \(copied))" }
  withBytes(parameterSets) { sets, setsLength in
    withBytes(gathered) { data, length in
      native_video_encoder_output(header, sets, setsLength, data, length)
    }
  }
  return nil
}

private final class StreamEncoders {
  static let shared = StreamEncoders()
  private let lock = NSLock()
  private var encoders: [UInt64: StreamEncoder] = [:]

  func insert(_ encoder: StreamEncoder) {
    lock.lock()
    defer { lock.unlock() }
    encoders[encoder.id] = encoder
  }

  func get(_ id: UInt64) -> StreamEncoder? {
    lock.lock()
    defer { lock.unlock() }
    return encoders[id]
  }

  func remove(_ id: UInt64) -> StreamEncoder? {
    lock.lock()
    defer { lock.unlock() }
    return encoders.removeValue(forKey: id)
  }
}

/// One session property, or nil when the encoder does not report it.
private func copyProperty(_ session: VTCompressionSession, _ key: CFString) -> CFTypeRef? {
  var value: CFTypeRef?
  let status = withUnsafeMutablePointer(to: &value) { VTSessionCopyProperty(session, key: key, allocator: nil, valueOut: $0) }
  return status == noErr ? value : nil
}

private func encoderOpenError(_ message: String, _ recovery: String) -> NativeVideoEncoderOpenResponse {
  NativeVideoEncoderOpenResponse(
    encoder_name: "".intoRustString(), hardware: false, refused_sessions: nil, error_message: message.intoRustString(),
    recovery_hint: recovery.intoRustString())
}

/// One way to create the session, tried in order until one succeeds.
private struct SessionAttempt {
  let label: String
  let specification: [CFString: Any]
  /// The specification guarantees the hardware encoder.
  let requiresHardware: Bool
}

private func sessionAttempts() -> [SessionAttempt] {
  var attempts: [SessionAttempt] = []
  if #available(macOS 11.3, *) {
    attempts.append(SessionAttempt(
      label: "hardware, low-latency rate control",
      specification: [
        kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true,
        kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
      ],
      requiresHardware: true))
  }
  attempts.append(SessionAttempt(
    label: "hardware",
    specification: [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true],
    requiresHardware: true))
  // Only when no hardware encoder takes this size: the software encoder
  // works, and the session reports `hardware: false`.
  attempts.append(SessionAttempt(label: "software fallback", specification: [:], requiresHardware: false))
  return attempts
}

func open_video_encoder(request: NativeVideoEncoderOpenRequest) -> NativeVideoEncoderOpenResponse {
  guard let width = Int32(exactly: request.width), let height = Int32(exactly: request.height), width > 0, height > 0 else {
    return encoderOpenError(
      "VideoToolbox encoder size \(request.width)x\(request.height) is out of range",
      "use a positive size within Int32 bounds")
  }
  var session: VTCompressionSession?
  var attempt: SessionAttempt?
  var refused: [String] = []
  if #available(macOS 11.3, *) {
  } else {
    // `sessionAttempts` skips the preferred session here; it still counts as
    // refused, so the fallback reason says why low latency is missing.
    refused.append("hardware, low-latency rate control: needs macOS 11.3")
  }
  for candidate in sessionAttempts() {
    var created: VTCompressionSession?
    let status = VTCompressionSessionCreate(
      allocator: nil, width: width, height: height, codecType: kCMVideoCodecType_H264,
      encoderSpecification: candidate.specification as CFDictionary, imageBufferAttributes: nil, compressedDataAllocator: nil,
      outputCallback: nil, refcon: nil, compressionSessionOut: &created)
    if status == noErr, let created {
      session = created
      attempt = candidate
      break
    }
    refused.append("\(candidate.label): status \(status)")
  }
  guard let session, let attempt else {
    return encoderOpenError(
      "VideoToolbox could not create an H.264 encoder at \(request.width)x\(request.height) (\(refused.joined(separator: "; ")))",
      "use a smaller size; H.264 refused 6016x3384 on Apple silicon")
  }

  // Frame order is part of the contract: chunks come back in submission
  // order, one per frame, so the session must not reorder (no B-frames), and
  // it must favour latency over quality.
  let required: [CFString: Any] = [
    kVTCompressionPropertyKey_RealTime: true,
    kVTCompressionPropertyKey_AllowFrameReordering: false,
  ]
  for (key, value) in required {
    let status = VTSessionSetProperty(session, key: key, value: value as CFTypeRef)
    if status != noErr {
      VTCompressionSessionInvalidate(session)
      return encoderOpenError("VideoToolbox refused \(key) (status \(status))", "report the macOS version and encoder")
    }
  }
  let frameRate = max(request.frame_rate, 1)
  let keyframeSeconds = max(Double(request.keyframe_interval_ms) / 1000, 0.1)
  let tuning: [CFString: Any] = [
    kVTCompressionPropertyKey_ProfileLevel: kVTProfileLevel_H264_High_AutoLevel,
    kVTCompressionPropertyKey_AverageBitRate: Int(request.target_bitrate_kbps) * 1000,
    kVTCompressionPropertyKey_ExpectedFrameRate: Int(frameRate),
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: keyframeSeconds,
    // Frames, by the shared rounding rule in `auv_driver_common`.
    kVTCompressionPropertyKey_MaxKeyFrameInterval: Int(request.keyframe_interval_frames),
  ]
  for (key, value) in tuning {
    let status = VTSessionSetProperty(session, key: key, value: value as CFTypeRef)
    // NOTICE(videotoolbox-property-support): an encoder may refuse a tuning
    // property (`kVTPropertyNotSupportedErr`, -12900) instead of ignoring it.
    // It then runs with its default for that key, which still produces a
    // valid stream, so the refusal is logged and open continues.
    if status != noErr {
      NSLog("auv video encoder: \(attempt.label) session refused \(key) (status \(status))")
    }
  }
  VTCompressionSessionPrepareToEncodeFrames(session)
  let encoderID = copyProperty(session, kVTCompressionPropertyKey_EncoderID) as? String
  // A hardware-requiring specification guarantees the hardware encoder; the
  // fallback asks the session, and an unanswered question counts as software.
  let usingHardware = copyProperty(session, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder) as? Bool
  let hardware = attempt.requiresHardware || usingHardware == true
  if !attempt.requiresHardware {
    NSLog("auv video encoder: no hardware H.264 encoder at \(request.width)x\(request.height) (\(refused.joined(separator: "; "))); using \(encoderID ?? "the software encoder")")
  }
  StreamEncoders.shared.insert(StreamEncoder(id: request.encoder_id, session: session))
  return NativeVideoEncoderOpenResponse(
    encoder_name: "videotoolbox.\(encoderID ?? "h264")".intoRustString(), hardware: hardware,
    refused_sessions: refused.isEmpty ? nil : refused.joined(separator: "; ").intoRustString(), error_message: nil, recovery_hint: nil)
}

/// Submits a retained stream frame. VideoToolbox retains the buffer until it
/// has encoded the frame, so Rust may release its handle right after.
func encode_stream_frame(encoder_id: UInt64, frame_handle: UInt64, pts_ns: Int64, submission: UInt64, force_key: Bool) -> NativeActionResponse {
  guard let encoder = StreamEncoders.shared.get(encoder_id) else {
    return nativeActionError("video encoder \(encoder_id) is not open", "open the encoder again")
  }
  guard let frame = RetainedFrames.shared.get(frame_handle) else {
    return nativeActionError("stream frame \(frame_handle) was released", "submit a newer frame")
  }
  let status = encoder.encode(buffer: frame.buffer, ptsNs: pts_ns, submission: submission, forceKey: force_key)
  if status != noErr {
    return nativeActionError("VideoToolbox rejected the frame (status \(status))", "submit a newer frame or reopen the encoder")
  }
  return nativeActionOk()
}

/// Emits every pending frame, then invalidates the session. Unknown ids are
/// already finished.
func finish_video_encoder(encoder_id: UInt64) -> NativeActionResponse {
  guard let encoder = StreamEncoders.shared.remove(encoder_id) else {
    return nativeActionOk()
  }
  let status = encoder.finish()
  guard status == noErr else {
    return nativeActionError(
      "VideoToolbox could not complete pending frames (status \(status)); frames still in flight may be lost",
      "the encoder is released; open a new one if needed")
  }
  return nativeActionOk()
}
