import CoreGraphics
import Foundation

@main
struct GeometryTests {
  static func main() {
    // https://github.com/moeru-ai/auv/issues/494
    // ROOT CAUSE:
    //
    // If WindowServer supplied sentinel or unrepresentable bounds, listing
    // trapped because decoding the dictionary did not validate its components.
    // Before the fix, Int64(Double) trapped on those decoded values.
    // The fix rejects invalid bounds before converting them to integers.
    for rect in [CGRect.null, CGRect.infinite] {
      precondition(roundedBounds(rect) == nil)
      precondition(boundsDict(rect.dictionaryRepresentation as NSDictionary) == nil)
    }

    // Exercise every component, including the rounded upper bound 2^63:
    // Double(Int64.max) is already outside the representable Int64 range.
    let invalid: [CGFloat] = [.nan, .infinity, -.infinity, 1e308, CGFloat(Double(Int64.max)), CGFloat(Double(Int64.min).nextDown)]
    for value in invalid {
      let rects = [
        CGRect(x: value, y: 0, width: 100, height: 100),
        CGRect(x: 0, y: value, width: 100, height: 100),
        CGRect(x: 0, y: 0, width: value, height: 100),
        CGRect(x: 0, y: 0, width: 100, height: value)
      ]
      precondition(finiteRoundedInt64(value) == nil)
      for rect in rects {
        precondition(roundedBounds(rect) == nil)
        precondition(boundsDict(rect.dictionaryRepresentation as NSDictionary) == nil)
      }
    }

    let fractional = CGRect(x: -1920.6, y: 1440.4, width: 640.5, height: 480.4)
    let bounds = roundedBounds(fractional)!
    precondition(bounds.x == -1921 && bounds.y == 1440 && bounds.width == 641 && bounds.height == 480)
    precondition(boundsDict(fractional.dictionaryRepresentation as NSDictionary) == ["x": -1921, "y": 1440, "width": 641, "height": 480])
    precondition(finiteRoundedInt64(-0.5) == -1)
    precondition(finiteRoundedInt64(CGFloat(Int64.min)) == Int64.min)
    precondition(finiteRoundedInt64(CGFloat(Double(Int64.max).nextDown)) == 9223372036854774784)
    precondition(boundsDict(nil) == nil)
    precondition(boundsDict([:]) == nil)
    precondition(roundedBounds(.zero) != nil)
    print("geometry: 26 invalid rectangles rejected; fractional, zero, Int64 boundary and dictionary checks passed")
  }
}
