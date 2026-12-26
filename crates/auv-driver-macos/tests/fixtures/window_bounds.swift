import CoreGraphics
import Foundation

private func expectNil(_ label: String, _ dict: NSDictionary?) {
  let parsed = parseWindowBounds(dict)
  precondition(parsed == nil, "\(label): expected nil, got \(String(describing: parsed))")
}

private func expectBounds(_ label: String, _ dict: NSDictionary, _ expected: NativeWindowBounds) {
  let parsed = parseWindowBounds(dict)
  precondition(parsed == expected, "\(label): expected \(expected), got \(String(describing: parsed))")
}

@main
struct WindowBoundsContractTests {
  static func main() {
    expectNil("nil dictionary", nil)
    expectNil("missing keys", ["X": 10.0, "Y": 20.0] as NSDictionary)
    expectNil("CGRect.null", CGRect.null.dictionaryRepresentation as NSDictionary)
    expectNil("CGRect.infinite", CGRect.infinite.dictionaryRepresentation as NSDictionary)
    expectNil(
      "positive infinity origin",
      ["X": Double.infinity, "Y": 0.0, "Width": 100.0, "Height": 100.0] as NSDictionary
    )
    expectNil(
      "negative infinity origin",
      ["X": -Double.infinity, "Y": 0.0, "Width": 100.0, "Height": 100.0] as NSDictionary
    )
    expectNil(
      "NaN size",
      ["X": 0.0, "Y": 0.0, "Width": Double.nan, "Height": 100.0] as NSDictionary
    )
    expectNil(
      "Int64 overflow coordinate",
      ["X": 1e30, "Y": 0.0, "Width": 100.0, "Height": 100.0] as NSDictionary
    )
    expectNil(
      "Double(Int64.max) rounds to 2^63 and overflows Int64",
      ["X": Double(Int64.max), "Y": 0.0, "Width": 100.0, "Height": 100.0] as NSDictionary
    )

    expectBounds(
      "ordinary fractional window bounds",
      ["X": -0.4, "Y": 12.6, "Width": 800.4, "Height": 600.5] as NSDictionary,
      NativeWindowBounds(x: 0, y: 13, width: 800, height: 601)
    )
    expectBounds(
      "negative coordinates on secondary display",
      ["X": -1440.2, "Y": -25.7, "Width": 1280.0, "Height": 720.0] as NSDictionary,
      NativeWindowBounds(x: -1440, y: -26, width: 1280, height: 720)
    )

    print("window bounds contract ok")
  }
}
