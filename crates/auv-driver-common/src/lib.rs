pub mod accessibility;
pub mod application;
pub mod capture;
mod capture_stream;
pub mod display;
pub mod error;
pub mod geometry;
pub mod input;
pub mod input_cancellation;
pub mod keyboard;
pub mod keyboard_input;
pub mod media;
pub mod mouse;
pub mod mouse_input;
pub mod permission;
pub mod readiness;
pub mod scroll_motion;
pub mod scroll_stream;
pub mod selector;
pub mod traits;
mod video_encoder;
pub mod vision;
pub mod window;

pub use accessibility::{AxFocusResult, AxTextRead, AxTextSelector, FocusTextOptions};
pub use application::{
  ActivationWindowObservation, ApplicationActivationMethod, ApplicationActivationResult, ApplicationActivationVerification,
  ApplicationIdKind,
};
pub use capture::{Activation, Capture, CaptureOptions, CaptureResolution, DisplayCapture, ImageView, RegionCapture};
pub use capture_stream::{
  CaptureStream, CaptureStreamCapability, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption,
  host_monotonic_ns,
};
pub use display::{Display, ObservedDisplays};
pub use error::{DriverError, DriverResult};
pub use geometry::{
  CameraPoint, CoordinateSpace, Edges, Insets, Length, PixelSize, Point, Point3, Position, Positional, Positioned, ProjectionBasis,
  ProjectionDerivationFamily, ProjectionSourceSpace, Rect, RelativeRect, ScreenPoint, Size, WindowPoint, WorldPoint,
};
pub use input::{
  ActivationPolicy, AppliedInputTiming, Click, ClickModifiers, ClickOptions, DisturbanceLevel, INPUT_ACTION_RESULT_PURPOSE,
  InputActionProgress, InputActionResult, InputAttempt, InputDeliveryPath, InputPolicy, InputPreparationLease, InputTarget, KeyPressOptions,
  KeyboardInput, KeyboardInputError, KeyboardInputProgress, MouseButton, PasteTextOptions, PrepareForInputOptions, PressKeysOptions, Scroll,
  ScrollDeliveryCandidate, ScrollDeliveryStrategy, ScrollOptions, TextSubmit, TypeTextOptions, WaitOptions, WindowClickStrategy,
  WindowInput,
};
pub use keyboard::{Key, Keysym, Modifier, is_terminal_emulator, split_key_combination};
pub use keyboard_input::{
  KeyboardBackend, KeyboardHold, KeyboardHoldController, KeyboardHoldId, KeyboardHoldIdentity, keyboard_hold_controller,
};
pub use mouse::{
  MouseCubicBezierSegment, MouseCurve, MouseCurveMapping, MouseMotionOptions, MouseMotionSample, MouseSamples, MouseStart, MoveMouseRequest,
};
pub use permission::{PermissionProbe, PermissionStatus};
pub use readiness::{ReadinessCheck, ReadinessCheckStatus, ReadinessProbeInput, ReadinessReport, ReadinessStatus};
pub use scroll_motion::{
  CumulativeQuantizer, MotionTiming, ScrollMotion, ScrollMotionProgress, ScrollMotionResult, ScrollMotionSchedule, TimingFunction,
};
pub use scroll_stream::{
  MAX_SCROLL_STREAM_LEASE, MAX_SCROLL_VELOCITY, ScrollStreamControl, ScrollStreamOptions, ScrollStreamProgress, ScrollStreamResult,
  ScrollStreamStopReason, ScrollVelocity,
};
pub use selector::{App, AppSelector, TextMatcher, WindowSelector};
pub use traits::{Driver, DriverDescriptor, DriverSession, PlatformKind};
pub use video_encoder::{
  EncodedChunk, EncodedSink, EncoderInfo, KeyFrame, VideoCodec, VideoEncoder, VideoEncoderCapability, VideoEncoderConfig,
};
pub use vision::{ImageMatch, ImageMatchResult, OcrMatch, OcrMatches, RecognizedText, TextRecognition, TextRecognitionOptions};
pub use window::{
  ObservedWindows, Window, WindowDesktop, WindowListFilter, WindowMutationAttempt, WindowMutationCandidate, WindowMutationKind,
  WindowMutationOptions, WindowMutationPath, WindowMutationPolicy, WindowMutationResult, WindowMutationStrategy, WindowMutationVerification,
  WindowRef, WindowState, WindowStateTarget, find_window, select_main_window,
};

#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;
