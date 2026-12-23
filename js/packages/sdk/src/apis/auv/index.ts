// Driver enums callers pass or read; without them clients mirror raw numbers.
export { PermissionStatus } from '../../gen/auv/api/driver/macos/v1/permission_pb'
export { ApplicationActivationMethod, ApplicationIdKind } from '../../gen/auv/api/driver/v1/application_pb'
export { CaptureResolution, CaptureSource, StreamFallbackCause } from '../../gen/auv/api/driver/v1/capture_pb'
export { StreamState } from '../../gen/auv/api/driver/v1/capture_stream_pb'

export {
  DisturbanceLevel,
  InputDeliveryPath,
  InputPolicy,
  MouseButton,
  ScrollDeliveryCandidate,
  ScrollStreamStopReason,
  ScrollUntilStopReason,
  StandardMotionTimingFunction,
  TextSubmit,
  WindowClickStrategy,
} from '../../gen/auv/api/driver/v1/input_pb'
export { BuiltInCursor, Easing } from '../../gen/auv/api/driver/v1/overlay_pb'
export { WindowStateTarget } from '../../gen/auv/api/driver/v1/window_pb'
export { WindowMutationPath } from '../../gen/auv/api/driver/v1/window_service_pb'
export { ImageEncoding } from '../../gen/auv/api/image/v1/image_pb'
export { createAuv } from './client'

export type { AuvClient, CreateClientOptions } from './client'
export { camelCaseName, discoverRunner } from './discover'
export type {
  DescribedRpcMethod,
  DiscoveredMethodEffect,
  DiscoveredRpcMethod,
  DiscoveredRunner,
  DiscoverRunnerOptions,
  InvokeDiscoveredOptions,
  MethodDocs,
  MethodPresentation,
} from './discover'
export { createRunnerClient, SCROLL_UNTIL_DEFAULTS, splitKeyCombination } from './driver'
export type {
  CaptureImage,
  CaptureImageOptions,
  CaptureOptions,
  CaptureTarget,
  FindDisplayTextOptions,
  FindWindowTextOptions,
  ListWindowsOptions,
  PointTarget,
  PressKeyOptions,
  RecognitionSource,
  RecognizeTextOptions,
  RunnerClient,
  RunnerRouteOptions,
  ScrollStreamBegin,
  ScrollStreamController,
  ScrollUntilCallOptions,
  ScrollUntilOptions,
  ScrollWithStep,
  StreamCaptureOptions,
  WindowClient,
  WindowFrameInit,
  WindowPasteTextOptions,
  WindowPressKeysOptions,
  WindowQuery,
  WindowTarget,
} from './driver'
export { above, at, below, center, contains, inset, intersect, leftOf, offset, Position, region, rightOf } from './geometry'
export type { Edges, Insets, Length, PointLike, RectLike } from './geometry'
export { inputActionProgress } from './input-failure'
export type { InputActionProgress } from './input-failure'
export { invokeDuplex, invokeServerStream, invokeUnary } from './invoke'
export type { InvokeDuplexOptions, InvokeServerStreamOptions, InvokeUnaryOptions } from './invoke'
export { protobufJsonSchema } from './json'
export type { ProtobufJsonSchema } from './json'
