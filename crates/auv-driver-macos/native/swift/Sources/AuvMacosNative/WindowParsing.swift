// Pure, AppKit/Accessibility-free parse layer for macOS window and display
// metadata.
//
// This file deliberately imports only `CoreGraphics`, `Darwin`, and
// `Foundation`, touching no `AppKit`, `ApplicationServices`, or `swift-bridge`
// types. Keeping coordinate rounding, bounds decoding, alpha visibility, and
// PID narrowing separate from the live WindowServer / AX calls lets a
// standalone `swiftc` harness compile and test this layer without linking the
// full `AuvMacosNative` module or requiring GUI/TCC permissions.
//
// Symbols are `internal` (not `private`) so `Window.swift`, `AxTree.swift`,
// and the standalone test harness (which compiles this exact source file
// directly) can call them.

import CoreGraphics
import Darwin
import Foundation

/// Rounds a finite `CGFloat` to the nearest integer and converts it to `Int64`,
/// returning `nil` when `value` is non-finite or its rounded value falls
/// outside the representable `Int64` range (`[-2^63, 2^63 - 1]`).
///
/// `Double(Int64.max)` rounds up to `2^63` (`0x1p63`), which is not
/// representable as `Int64` and traps under `Int64(_:)`; `Int64(exactly:)`
/// rejects `0x1p63` while accepting `-0x1p63` (`Int64.min`) and the largest
/// representable IEEE-754 double below `2^63`.
func safeRoundedInt64(_ value: CGFloat) -> Int64? {
  let doubleValue = Double(value)
  guard doubleValue.isFinite else { return nil }
  return Int64(exactly: doubleValue.rounded())
}

/// Decodes a CoreGraphics `kCGWindowBounds` dictionary into rounded `Int64`
/// coordinates, returning `nil` for missing, malformed, null, infinite,
/// non-finite, or out-of-range rectangles without trapping.
func boundsDict(_ value: NSDictionary?) -> [String: Int64]? {
  guard let value else { return nil }
  // NOTICE: `CGRectMakeWithDictionaryRepresentation` calls `CFNumberGetValue`
  // on the dictionary entries without type-checking them first and throws an
  // ObjC `NSInvalidArgumentException` if a value is not a `CFNumber`.
  for key in ["X", "Y", "Width", "Height"] {
    guard let entry = value[key], CFGetTypeID(entry as CFTypeRef) == CFNumberGetTypeID() else {
      return nil
    }
  }
  var rect = CGRect.zero
  guard CGRectMakeWithDictionaryRepresentation(value, &rect) else { return nil }
  guard !rect.isNull, !rect.isInfinite else { return nil }
  guard
    let x = safeRoundedInt64(rect.origin.x),
    let y = safeRoundedInt64(rect.origin.y),
    let width = safeRoundedInt64(rect.size.width),
    let height = safeRoundedInt64(rect.size.height)
  else {
    return nil
  }
  return [
    "x": x,
    "y": y,
    "width": width,
    "height": height
  ]
}

/// Validates a positive macOS process identifier that fits in `pid_t` (`Int32`)
/// without trapping on narrowing conversion.
func validPid<T: BinaryInteger>(_ pid: T) -> pid_t? {
  guard pid > 0, let narrowed = pid_t(exactly: pid) else { return nil }
  return narrowed
}

/// Returns `true` only when a window's `kCGWindowAlpha` is a finite value
/// strictly greater than zero. Rejects `0`, negative values, `NaN`, and `±Inf`.
func isVisibleAlpha(_ alpha: Double) -> Bool {
  alpha.isFinite && alpha > 0
}
