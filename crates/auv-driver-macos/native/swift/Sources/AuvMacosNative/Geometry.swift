import CoreGraphics
import Foundation

// Keep native geometry conversion independent of the Rust bridge so the exact
// WindowServer/AX conversion policy can run in a standalone Swift test harness.
func finiteRoundedInt64(_ value: CGFloat) -> Int64? {
  // WindowServer and AX may supply NaN, infinity or values outside Int64.
  // An ordinary Int64 initializer traps; exactly also rejects rounded 2^63.
  guard value.isFinite else { return nil }
  return Int64(exactly: value.rounded())
}

func roundedBounds(_ rect: CGRect) -> (x: Int64, y: Int64, width: Int64, height: Int64)? {
  guard !rect.isNull, !rect.isInfinite,
        let x = finiteRoundedInt64(rect.origin.x),
        let y = finiteRoundedInt64(rect.origin.y),
        let width = finiteRoundedInt64(rect.size.width),
        let height = finiteRoundedInt64(rect.size.height) else { return nil }
  return (x, y, width, height)
}

func boundsDict(_ value: NSDictionary?) -> [String: Int64]? {
  guard let value else { return nil }
  var rect = CGRect.zero
  guard CGRectMakeWithDictionaryRepresentation(value, &rect),
        let bounds = roundedBounds(rect) else { return nil }
  return ["x": bounds.x, "y": bounds.y, "width": bounds.width, "height": bounds.height]
}
