import CoreGraphics
import Foundation

// Pure CoreGraphics window-bounds parsing extracted from `Window.swift` so
// standalone `swiftc` contract tests can exercise `CGRect` edge cases without
// linking the Rust `swift-bridge` static library (same pattern as `AxPath.swift`).
struct NativeWindowBounds: Equatable {
  let x: Int64
  let y: Int64
  let width: Int64
  let height: Int64
}

func parseWindowBounds(_ value: NSDictionary?) -> NativeWindowBounds? {
  guard let value else { return nil }
  var rect = CGRect.zero
  guard CGRectMakeWithDictionaryRepresentation(value, &rect),
        !rect.isNull,
        !rect.isInfinite,
        let x = Int64(exactly: rect.origin.x.rounded()),
        let y = Int64(exactly: rect.origin.y.rounded()),
        let width = Int64(exactly: rect.size.width.rounded()),
        let height = Int64(exactly: rect.size.height.rounded()) else {
    return nil
  }
  return NativeWindowBounds(x: x, y: y, width: width, height: height)
}
