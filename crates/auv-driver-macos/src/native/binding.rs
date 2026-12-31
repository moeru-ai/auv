// File: src/driver/macos/native/ffi.rs
#[swift_bridge::bridge]
pub(crate) mod ffi {
  // swift-bridge 0.1.59 has not proven Vec<transparent struct> reliable for
  // candidate lists in this repo. Use split vectors or an explicit Rust decode
  // layer for repeated structured records until a newer spike proves otherwise.

  enum NativePermissionStatus {
    Granted,
    Missing,
    TimedOut,
    Failed,
    Unknown,
  }

  enum NativeHumanApprovalStatus {
    Approved,
    Declined,
    TimedOut,
    Unavailable,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativePermissionProbeResponse {
    screen_recording: NativePermissionStatus,
    screen_capture_kit: NativePermissionStatus,
    screen_capture_kit_error: Option<String>,
    accessibility: NativePermissionStatus,
    automation_to_system_events: NativePermissionStatus,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeLiveFrontmostResponse {
    bundle_id: Option<String>,
    unavailable_reason: Option<String>,
    retryable: bool,
  }

  enum NativeApplicationActivationStatus {
    Activated,
    Launched,
    NotFound,
    Ambiguous,
    Failed,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeApplicationActivationResponse {
    status: NativeApplicationActivationStatus,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeHumanApprovalResponse {
    status: NativeHumanApprovalStatus,
    approved_at_unix_ms: i64,
    mechanism: String,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  // `bounds_*` and `visible_*` are Cocoa screen coordinates (bottom-left
  // origin, y up), primary display first.
  // `decode_display_response` converts them to global CG coordinates.
  #[swift_bridge(swift_repr = "struct")]
  struct NativeDisplayListResponse {
    captured_at: String,
    ids: Vec<i64>,
    main_flags: Vec<bool>,
    built_in_flags: Vec<bool>,
    bounds_x_values: Vec<i64>,
    bounds_y_values: Vec<i64>,
    bounds_width_values: Vec<i64>,
    bounds_height_values: Vec<i64>,
    visible_bounds_known: Vec<bool>,
    visible_x_values: Vec<i64>,
    visible_y_values: Vec<i64>,
    visible_width_values: Vec<i64>,
    visible_height_values: Vec<i64>,
    scale_factors: Vec<f64>,
    pixel_width_values: Vec<i64>,
    pixel_height_values: Vec<i64>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowListRequest {
    limit: i64,
    app_filter: String,
    // List off-screen windows that AX reports for a regular application
    // (minimized windows) and read AX window state. False keeps the cheaper
    // on-screen-only listing without AX reads.
    include_offscreen: bool,
  }

  enum NativeWindowMutationKind {
    Minimize,
    Unminimize,
    Raise,
  }

  // One AX geometry write. `AXPosition` is written before `AXSize`.
  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowFrameWriteRequest {
    pid: i64,
    window_number: i64,
    write_position: bool,
    x: f64,
    y: f64,
    write_size: bool,
    width: f64,
    height: f64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeDisplayServerFrameResponse {
    found: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale_factor: f64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowServerOwnerResponse {
    found: bool,
    owner_pid: i64,
    owner_name: Option<String>,
    executable_name: Option<String>,
    localized_name: Option<String>,
    bundle_id: Option<String>,
  }

  // The WindowServer (`CGWindowList`) frame of one window.
  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowServerFrameResponse {
    found: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowMutationRequest {
    pid: i64,
    window_number: i64,
    title: String,
    kind: NativeWindowMutationKind,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowMutationResponse {
    performed_action: String,
    // How the AX window was resolved, for attempt diagnostics. The caller
    // reads the window state back through the listing.
    path: String,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowListResponse {
    observed_at: String,
    frontmost_app_name: String,
    frontmost_app_bundle_id: String,
    frontmost_window_title: String,
    app_names: Vec<String>,
    owner_pids: Vec<i64>,
    owner_bundle_ids: Vec<String>,
    window_numbers: Vec<i64>,
    layers: Vec<i64>,
    titles: Vec<String>,
    x_values: Vec<i64>,
    y_values: Vec<i64>,
    width_values: Vec<i64>,
    height_values: Vec<i64>,
    // False for windows listed only through `include_offscreen`.
    on_screen_flags: Vec<bool>,
    // True when the window was matched to an AX window, so the minimized and
    // full-screen flags below are read values rather than defaults.
    ax_state_flags: Vec<bool>,
    minimized_flags: Vec<bool>,
    fullscreen_flags: Vec<bool>,
    focused_flags: Vec<bool>,
    // True when `focused_flags` were read: Accessibility is trusted and the
    // frontmost application is known.
    focus_known: bool,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeBundleIdsByPidRequest {
    pids: Vec<i64>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeBundleIdsByPidResponse {
    pids: Vec<i64>,
    bundle_ids: Vec<String>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxTreeRequest {
    app: String,
    max_depth: i64,
    max_children: i64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxTreeResponse {
    observed_at: String,
    app_name: String,
    bundle_id: String,
    pid: i64,
    window_title: String,
    root_role: String,
    depths: Vec<i64>,
    paths: Vec<String>,
    roles: Vec<String>,
    subroles: Vec<String>,
    titles: Vec<String>,
    descriptions: Vec<String>,
    helps: Vec<String>,
    identifiers: Vec<String>,
    placeholders: Vec<String>,
    values: Vec<String>,
    focused_values: Vec<bool>,
    x_values: Vec<i64>,
    y_values: Vec<i64>,
    width_values: Vec<i64>,
    height_values: Vec<i64>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxActionRequest {
    pid: i64,
    path: String,
    expected_role: String,
    action_name: String,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxActionResponse {
    performed_action: String,
    available_actions: String,
    role: String,
    subrole: String,
    title: String,
    description: String,
    identifier: String,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxNodeInspectionRequest {
    pid: i64,
    path: String,
    expected_role: String,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxNodeInspectionResponse {
    role: String,
    available_actions: Vec<String>,
    available_attributes: Vec<String>,
    children_count: i64,
    visible_children_count: i64,
    contents_count: i64,
    navigation_children_count: i64,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxFocusRequest {
    pid: i64,
    path: String,
    expected_role: String,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeAxFocusResponse {
    set_attribute: String,
    was_already_focused: bool,
    role: String,
    subrole: String,
    title: String,
    description: String,
    identifier: String,
    placeholder: String,
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeOcrTextRequest {
    image_path: String,
    query: String,
    exact: bool,
    case_sensitive: bool,
    max_observations: i64,
    custom_words: Vec<String>,
    recognition_languages: Vec<String>,
    crop_enabled: bool,
    crop_x: i64,
    crop_y: i64,
    crop_width: i64,
    crop_height: i64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeOcrRgbaRequest {
    image_width: i64,
    image_height: i64,
    rgba_bytes: Vec<u8>,
    query: String,
    exact: bool,
    case_sensitive: bool,
    max_observations: i64,
    custom_words: Vec<String>,
    recognition_languages: Vec<String>,
    crop_enabled: bool,
    crop_x: i64,
    crop_y: i64,
    crop_width: i64,
    crop_height: i64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeOcrTextResponse {
    recognized_at: String,
    image_path: String,
    image_width: i64,
    image_height: i64,
    query: String,
    exact: bool,
    case_sensitive: bool,
    normalized_query: String,
    crop_enabled: bool,
    crop_x: i64,
    crop_y: i64,
    crop_width: i64,
    crop_height: i64,
    ocr_scale_factor: f64,
    match_indices: Vec<i64>,
    texts: Vec<String>,
    confidences: Vec<f64>,
    x_values: Vec<i64>,
    y_values: Vec<i64>,
    width_values: Vec<i64>,
    height_values: Vec<i64>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowCaptureRequest {
    window_id: i64,
    /// One pixel per point instead of the backing scale.
    logical: bool,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeWindowAxSizeResponse {
    // False when the window has no AX element or Accessibility is not granted.
    found: bool,
    width: f64,
    height: f64,
    minimized: bool,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeImageCaptureResponse {
    image_width: i64,
    image_height: i64,
    // Window frame in points that ScreenCaptureKit captured (`SCWindow.frame`).
    // Display captures leave these zero; DisplayApi supplies their bounds.
    window_x: f64,
    window_y: f64,
    window_width: f64,
    window_height: f64,
    rgba_bytes: Vec<u8>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  // What a capture stream captures; `NativeStreamOpenRequest.target_id`
  // names it: a `CGWindowID` for `Window`, a `CGDirectDisplayID` for
  // `Display`. Plain comments: swift-bridge 0.1.59 rejects doc attributes on
  // shared enums.
  enum NativeStreamTarget {
    Window,
    Display,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeStreamOpenRequest {
    /// Rust-chosen id the native callbacks report frames under.
    stream_id: u64,
    target: NativeStreamTarget,
    target_id: i64,
    /// One pixel per point instead of the backing scale.
    logical: bool,
    max_fps: u32,
    /// `SCStreamConfiguration.queueDepth`; Swift clamps it to 3...8.
    queue_depth: u32,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeStreamOpenResponse {
    pixel_width: i64,
    pixel_height: i64,
    // Target frame in global points when the stream opened: `SCWindow.frame`
    // or `SCDisplay.frame`.
    frame_x: f64,
    frame_y: f64,
    frame_width: f64,
    frame_height: f64,
    /// Backing pixels per point of the target (`pointPixelScale`), also for
    /// a logical stream.
    point_pixel_scale: f64,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  // One complete stream frame, as the SCK sample callback reports it.
  #[swift_bridge(swift_repr = "struct")]
  struct NativeStreamFrame {
    stream_id: u64,
    /// `RetainedFrames` handle of the pixel buffer; Rust releases it.
    frame_handle: u64,
    arrival_ns: i64,
    /// Presentation time in host ns, or negative when SCK gave none.
    source_ns: i64,
    sequence: u64,
    /// Content size in buffer pixels.
    width: u32,
    height: u32,
    /// `SCStreamFrameInfo.contentScale`: output pixels per backing pixel of
    /// the content. Below 1 when SCK shrank content larger than the
    /// configured size into the buffer, and for every logical stream on a
    /// display with a backing scale above 1.
    content_scale: f64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeVideoEncoderOpenRequest {
    /// Rust-chosen id the native callbacks report chunks under.
    encoder_id: u64,
    width: u32,
    height: u32,
    target_bitrate_kbps: u32,
    frame_rate: u32,
    keyframe_interval_ms: u32,
    /// `VideoEncoderConfig::keyframe_interval_frames`.
    keyframe_interval_frames: u32,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeVideoEncoderOpenResponse {
    /// `videotoolbox.<kVTCompressionPropertyKey_EncoderID>`.
    encoder_name: String,
    /// Whether the session runs on the hardware encoder.
    hardware: bool,
    /// The preferred sessions VideoToolbox refused before the open one, as
    /// `<attempt>: <cause>` joined by `; `. `None` when the first attempt
    /// (hardware, low-latency rate control) opened. Rust words it into
    /// `EncoderInfo::fallback_reason`.
    refused_sessions: Option<String>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  // One encoded sample, as the VideoToolbox output handler reports it. The
  // bytes travel as raw pointers next to it.
  #[swift_bridge(swift_repr = "struct")]
  struct NativeEncodedSample {
    encoder_id: u64,
    /// Encoder-local submission number `encode_stream_frame` was called with.
    submission: u64,
    key: bool,
    /// Host monotonic ns when the output handler ran.
    encoded_ns: i64,
    /// Byte width of the big-endian NAL length prefixes in the AVCC data.
    nal_length_size: u32,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeVisualRowsRequest {
    image_path: String,
    crop_enabled: bool,
    crop_x: i64,
    crop_y: i64,
    crop_width: i64,
    crop_height: i64,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeVisualRowsResponse {
    detected_at: String,
    image_path: String,
    image_width: i64,
    image_height: i64,
    crop_enabled: bool,
    crop_x: i64,
    crop_y: i64,
    crop_width: i64,
    crop_height: i64,
    analysis_strip_x: i64,
    analysis_strip_y: i64,
    analysis_strip_width: i64,
    analysis_strip_height: i64,
    row_indices: Vec<i64>,
    x_values: Vec<i64>,
    y_values: Vec<i64>,
    width_values: Vec<i64>,
    height_values: Vec<i64>,
    peak_densities: Vec<f64>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeActionResponse {
    ok: bool,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  // Private to the signed Device Entry Host. Each failure is a fixed,
  // non-secret stage; native error strings never cross this boundary.
  enum NativeDeviceUnlockOutcome {
    Submitted,
    InvalidRequest,
    IdentityMismatch,
    PermissionMissing,
    SessionChanged,
    EventUnavailable,
    WakeUnavailable,
    FocusUnavailable,
    FocusLost,
    DeadlineExceeded,
  }

  // The signed Aqua helper calls this only for one selected usable console.
  // Posting the shortcut is not proof that the OS locked the session.
  enum NativeDeviceLockOutcome {
    Submitted,
    AlreadyLocked,
    IdentityMismatch,
    PermissionMissing,
    SessionChanged,
    EventUnavailable,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeMouseLocationResponse {
    x: f64,
    y: f64,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeTeachClickResponse {
    x: f64,
    y: f64,
    button_code: i32,
    captured_at_unix_ms: i64,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  #[swift_bridge(swift_repr = "struct")]
  struct NativeClipboardSnapshotResponse {
    payload: Option<String>,
    error_message: Option<String>,
    recovery_hint: Option<String>,
  }

  extern "Swift" {
    fn probe_permissions() -> NativePermissionProbeResponse;
    fn request_human_approval(reason: String, timeout_ms: u64) -> NativeHumanApprovalResponse;
    fn list_displays() -> NativeDisplayListResponse;
    fn list_windows(request: NativeWindowListRequest) -> NativeWindowListResponse;
    fn mutate_window(request: NativeWindowMutationRequest) -> NativeWindowMutationResponse;
    fn write_window_frame(request: NativeWindowFrameWriteRequest) -> NativeActionResponse;
    fn display_server_frame(display_id: u32) -> NativeDisplayServerFrameResponse;
    fn window_server_owner(window_number: i64) -> NativeWindowServerOwnerResponse;
    fn window_server_frame(window_number: i64) -> NativeWindowServerFrameResponse;
    fn bundle_ids_by_pid(request: NativeBundleIdsByPidRequest) -> NativeBundleIdsByPidResponse;
    fn capture_ax_tree(request: NativeAxTreeRequest) -> NativeAxTreeResponse;
    fn perform_ax_action(request: NativeAxActionRequest) -> NativeAxActionResponse;
    fn set_ax_focused(request: NativeAxFocusRequest) -> NativeAxFocusResponse;
    fn inspect_ax_node(request: NativeAxNodeInspectionRequest) -> NativeAxNodeInspectionResponse;
    fn find_ocr_text(request: NativeOcrTextRequest) -> NativeOcrTextResponse;
    fn find_ocr_text_rgba(request: NativeOcrRgbaRequest) -> NativeOcrTextResponse;
    fn capture_window_image(request: NativeWindowCaptureRequest) -> NativeImageCaptureResponse;
    fn window_ax_size(pid: i64, window_number: i64) -> NativeWindowAxSizeResponse;
    fn capture_display_image(display_id: u32, logical: bool) -> NativeImageCaptureResponse;
    fn capture_display_without_self(display_id: u32) -> NativeImageCaptureResponse;
    fn prepare_capture_stream(request: NativeStreamOpenRequest) -> NativeStreamOpenResponse;
    fn start_capture_stream(stream_id: u64) -> NativeActionResponse;
    fn stop_capture_stream(stream_id: u64) -> NativeActionResponse;
    fn release_stream_frame(handle: u64);
    fn copy_stream_frame_rgba(handle: u64, destination: *mut u8, capacity: usize) -> bool;
    fn open_video_encoder(request: NativeVideoEncoderOpenRequest) -> NativeVideoEncoderOpenResponse;
    fn encode_stream_frame(encoder_id: u64, frame_handle: u64, pts_ns: i64, submission: u64, force_key: bool) -> NativeActionResponse;
    fn finish_video_encoder(encoder_id: u64) -> NativeActionResponse;
    fn find_visual_rows(request: NativeVisualRowsRequest) -> NativeVisualRowsResponse;
    fn click_point(x: f64, y: f64, button_code: i32, click_count: i64, click_interval_ms: u64, modifier_flags: u64) -> NativeActionResponse;
    fn window_pointer_event(
      pid: i64,
      window_number: i64,
      x: f64,
      y: f64,
      local_x: f64,
      local_y: f64,
      button_code: i32,
      phase: u8,
    ) -> NativeActionResponse;
    fn pointer_event(x: f64, y: f64, button_code: i32, phase: u8) -> NativeActionResponse;
    fn move_point(x: f64, y: f64, button_code: i32) -> NativeActionResponse;
    fn click_window_point(
      pid: i64,
      window_number: i64,
      screen_x: f64,
      screen_y: f64,
      window_x: f64,
      window_y: f64,
      button_code: i32,
      click_count: i64,
      click_interval_ms: u64,
      window_strategy_code: i32,
      modifier_flags: u64,
    ) -> NativeActionResponse;
    fn current_mouse_location() -> NativeMouseLocationResponse;
    fn teach_next_click(prompt: String, timeout_ms: u64) -> NativeTeachClickResponse;
    fn scroll_point(x: f64, y: f64, delta_x: f64, delta_y: f64) -> NativeActionResponse;
    fn scroll_window_point(
      pid: i64,
      window_number: i64,
      screen_x: f64,
      screen_y: f64,
      window_x: f64,
      window_y: f64,
      delta_x: f64,
      delta_y: f64,
    ) -> NativeActionResponse;
    fn running_application_pid(bundle_id: String) -> i64;
    fn activate_input_process(pid: i64) -> NativeActionResponse;
    fn live_frontmost_application_id(requested_bundle_id: String) -> NativeLiveFrontmostResponse;
    fn activate_application(bundle_id: String) -> NativeApplicationActivationResponse;
    fn validate_input_target(pid: i64, window_number: i64, require_window_focus: bool) -> NativeActionResponse;
    fn confirm_input_focus(pid: i64, window_number: i64) -> NativeActionResponse;
    fn type_text_foreground(text: String, inter_char_delay_ms: u64) -> NativeActionResponse;
    // NOTICE(device-entry-macos-host): Only an installed, signed graphical
    // helper may call this lock-screen HID route after Device policy and
    // same-session checks. Ordinary input continues to use its own path.
    fn submit_locked_session_credential(
      credential: Vec<u8>,
      expected_uid: u32,
      selector: String,
      posting_budget_seconds: f64,
    ) -> NativeDeviceUnlockOutcome;
    fn lock_selected_session(expected_uid: u32, selector: String) -> NativeDeviceLockOutcome;
    fn press_keys_foreground(key_codes: Vec<i32>) -> NativeActionResponse;
    fn press_keys_in_window(pid: i64, window_number: i64, key_codes: Vec<i32>) -> NativeActionResponse;
    fn key_transition(pid: i64, window_number: i64, key_code: i32, down: bool, flags: u64) -> NativeActionResponse;
    fn press_key_foreground(key_code: i32) -> NativeActionResponse;
    fn hotkey_foreground(key_code: i32, command: bool, shift: bool, option: bool, control: bool) -> NativeActionResponse;
    fn type_text_in_window(pid: i64, window_number: i64, text: String, inter_char_delay_ms: u64) -> NativeActionResponse;
    fn press_key_in_window(pid: i64, window_number: i64, key_code: i32) -> NativeActionResponse;
    fn hotkey_in_window(
      pid: i64,
      window_number: i64,
      key_code: i32,
      command: bool,
      shift: bool,
      option: bool,
      control: bool,
    ) -> NativeActionResponse;
    fn capture_clipboard() -> NativeClipboardSnapshotResponse;
    fn restore_clipboard(snapshot_payload: String) -> NativeActionResponse;
    fn set_clipboard_text(text: String) -> NativeActionResponse;
  }

  extern "Rust" {
    // Copies `len` bytes at `bytes` into a Rust `Vec<u8>` in one call.
    fn native_byte_vec_from_raw(bytes: *const u8, len: usize) -> Vec<u8>;
    // Capture stream callbacks, called on the stream's SCK sample queue. See
    // `native::capture_stream`.
    fn native_capture_stream_frame(frame: NativeStreamFrame);
    fn native_capture_stream_unchanged(stream_id: u64, arrival_ns: i64);
    fn native_capture_stream_interrupted(stream_id: u64, lost: bool, reason: String);
    // Video encoder callbacks, called on VideoToolbox's output thread. See
    // `native::video_encoder`. `parameter_sets` is the SPS and PPS in Annex B
    // form (empty for non-key samples); `avcc` is the sample's
    // length-prefixed NAL units.
    fn native_video_encoder_output(
      sample: NativeEncodedSample,
      parameter_sets: *const u8,
      parameter_sets_len: usize,
      avcc: *const u8,
      avcc_len: usize,
    );
    fn native_video_encoder_failed(encoder_id: u64, submission: u64, reason: String);
    // VideoToolbox dropped `submission` on purpose (real-time rate control);
    // the stream stays decodable, so this is not a failure.
    fn native_video_encoder_dropped(encoder_id: u64, submission: u64);
  }
}

/// Bulk byte transfer from Swift: `RustVec<UInt8>` only offers per-element
/// `push`, one FFI call per byte.
///
/// NOTICE(swift-bridge-bulk-bytes): pushing an 81 MB Retina window capture
/// byte by byte took ~2.5 s of a ~4 s capture (release build, 2026-10-07).
/// swift-bridge 0.1.59 generates no bulk constructor for `RustVec`; remove this
/// once it does.
fn native_byte_vec_from_raw(bytes: *const u8, len: usize) -> Vec<u8> {
  // SAFETY: Swift passes the base address and count of a live `[UInt8]`
  // buffer (`withUnsafeBufferPointer`) that outlives this call.
  unsafe { borrowed_bytes(bytes, len) }.to_vec()
}

fn native_capture_stream_frame(frame: ffi::NativeStreamFrame) {
  super::capture_stream::deliver_frame(frame);
}

fn native_capture_stream_unchanged(stream_id: u64, arrival_ns: i64) {
  super::capture_stream::deliver_unchanged(stream_id, arrival_ns);
}

fn native_capture_stream_interrupted(stream_id: u64, lost: bool, reason: String) {
  super::capture_stream::deliver_interruption(stream_id, lost, reason);
}

fn native_video_encoder_output(
  sample: ffi::NativeEncodedSample,
  parameter_sets: *const u8,
  parameter_sets_len: usize,
  avcc: *const u8,
  avcc_len: usize,
) {
  // SAFETY: Swift passes base addresses and counts of buffers it keeps alive
  // for the whole synchronous call (a `[UInt8]` and the sample's contiguous
  // `CMBlockBuffer` memory); Rust copies out of them before returning.
  let (parameter_sets, avcc) = unsafe { (borrowed_bytes(parameter_sets, parameter_sets_len), borrowed_bytes(avcc, avcc_len)) };
  super::video_encoder::deliver_sample(sample, parameter_sets, avcc);
}

/// `len` bytes at `bytes`, or an empty slice for a null or empty buffer.
///
/// # Safety
///
/// A non-null `bytes` must point to `len` readable bytes that stay valid and
/// unmodified for `'a`.
unsafe fn borrowed_bytes<'a>(bytes: *const u8, len: usize) -> &'a [u8] {
  if bytes.is_null() || len == 0 {
    return &[];
  }
  // SAFETY: upheld by the caller.
  unsafe { std::slice::from_raw_parts(bytes, len) }
}

fn native_video_encoder_failed(encoder_id: u64, submission: u64, reason: String) {
  super::video_encoder::deliver_failure(encoder_id, submission, reason);
}

fn native_video_encoder_dropped(encoder_id: u64, submission: u64) {
  super::video_encoder::deliver_drop(encoder_id, submission);
}

#[cfg(test)]
#[path = "binding_test.rs"]
mod tests;
