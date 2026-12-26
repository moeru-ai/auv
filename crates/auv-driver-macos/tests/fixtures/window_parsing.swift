import CoreGraphics
import Darwin
import Foundation

private func makeBoundsDict(x: Double, y: Double, width: Double, height: Double) -> NSDictionary {
  [
    "X": x,
    "Y": y,
    "Width": width,
    "Height": height
  ]
}

@main
struct WindowParsingTests {
  static func main() {
    let maxRepresentableDouble = (0x1p63 as Double).nextDown
    let maxRepresentableInt64: Int64 = 9_223_372_036_854_774_784
    let minRepresentableDouble = -0x1p63 as Double
    let belowMinRepresentableDouble = minRepresentableDouble.nextDown

    // safeRoundedInt64 rejects non-finite and out-of-Int64-range values without trapping.
    precondition(safeRoundedInt64(.nan) == nil)
    precondition(safeRoundedInt64(.infinity) == nil)
    precondition(safeRoundedInt64(-.infinity) == nil)
    precondition(safeRoundedInt64(CGFloat(Double(Int64.max))) == nil)
    precondition(safeRoundedInt64(CGFloat(0x1p63 as Double)) == nil)
    precondition(safeRoundedInt64(.greatestFiniteMagnitude) == nil)
    precondition(safeRoundedInt64(-1e20) == nil)
    precondition(safeRoundedInt64(CGFloat(belowMinRepresentableDouble)) == nil)

    // safeRoundedInt64 rounds valid values including -0.0, negatives, and Int64 boundaries.
    precondition(safeRoundedInt64(0.0) == 0)
    precondition(safeRoundedInt64(-0.0) == 0)
    precondition(safeRoundedInt64(-0.4) == 0)
    precondition(safeRoundedInt64(-0.5) == -1)
    precondition(safeRoundedInt64(0.5) == 1)
    precondition(safeRoundedInt64(-1920.4) == -1920)
    precondition(safeRoundedInt64(-1080.6) == -1081)
    precondition(safeRoundedInt64(CGFloat(minRepresentableDouble)) == Int64.min)
    precondition(safeRoundedInt64(CGFloat(maxRepresentableDouble)) == maxRepresentableInt64)

    // boundsDict returns nil on missing, malformed, null, infinite, non-finite, or out-of-range rects.
    precondition(boundsDict(nil) == nil)
    precondition(boundsDict([:]) == nil)
    precondition(boundsDict(["X": "bad"]) == nil)
    precondition(boundsDict(["X": true, "Y": 0.0, "Width": 100.0, "Height": 100.0]) == nil)
    precondition(boundsDict(CGRect.null.dictionaryRepresentation as NSDictionary) == nil)
    precondition(boundsDict(CGRect.infinite.dictionaryRepresentation as NSDictionary) == nil)
    precondition(boundsDict(makeBoundsDict(x: .nan, y: 0, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: .nan, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: 0, width: .nan, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: 0, width: 100, height: .nan)) == nil)
    precondition(boundsDict(makeBoundsDict(x: .infinity, y: 0, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: -.infinity, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: 0, width: .infinity, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: 0, width: 100, height: -.infinity)) == nil)
    precondition(boundsDict(makeBoundsDict(x: Double(Int64.max), y: 0, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: 0, y: Double(CGFloat.greatestFiniteMagnitude), width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: -1e20, y: 0, width: 100, height: 100)) == nil)
    precondition(boundsDict(makeBoundsDict(x: belowMinRepresentableDouble, y: 0, width: 100, height: 100)) == nil)

    // boundsDict rounds valid multi-monitor and representable Int64 boundary rects accurately.
    let multiMonitor = CGRect(x: -1920.4, y: -1080.6, width: 1920.0, height: 1080.0)
    precondition(
      boundsDict(multiMonitor.dictionaryRepresentation as NSDictionary) == [
        "x": -1920,
        "y": -1081,
        "width": 1920,
        "height": 1080
      ]
    )

    let negativeZero = makeBoundsDict(x: -0.4, y: -0.5, width: 1440.5, height: 900.4)
    precondition(
      boundsDict(negativeZero) == [
        "x": 0,
        "y": -1,
        "width": 1441,
        "height": 900
      ]
    )

    let boundaryRect = makeBoundsDict(
      x: minRepresentableDouble,
      y: maxRepresentableDouble,
      width: 100.0,
      height: 200.0
    )
    precondition(
      boundsDict(boundaryRect) == [
        "x": Int64.min,
        "y": maxRepresentableInt64,
        "width": 100,
        "height": 200
      ]
    )

    // validPid rejects non-positive and out-of-Int32-range PIDs without trapping.
    precondition(validPid(-1) == nil)
    precondition(validPid(0) == nil)
    precondition(validPid(Int(Int32.max) + 1) == nil)
    precondition(validPid(Int(Int32.min) - 1) == nil)
    precondition(validPid(Int.max) == nil)
    precondition(validPid(Int.min) == nil)
    precondition(validPid(Int64(-1)) == nil)
    precondition(validPid(Int64(0)) == nil)
    precondition(validPid(Int64(Int32.max) + 1) == nil)
    precondition(validPid(Int64.max) == nil)
    precondition(validPid(Int64.min) == nil)

    // validPid accepts positive PIDs within Int32 range.
    precondition(validPid(1) == pid_t(1))
    precondition(validPid(Int(Int32.max)) == pid_t(Int32.max))
    precondition(validPid(Int64(1)) == pid_t(1))
    precondition(validPid(Int64(Int32.max)) == pid_t(Int32.max))

    // isVisibleAlpha rejects NaN, non-positive, and infinite alpha values.
    precondition(!isVisibleAlpha(Double.nan))
    precondition(!isVisibleAlpha(0.0))
    precondition(!isVisibleAlpha(-0.0))
    precondition(!isVisibleAlpha(-0.5))
    precondition(!isVisibleAlpha(Double.infinity))
    precondition(!isVisibleAlpha(-Double.infinity))
    precondition(isVisibleAlpha(0.01))
    precondition(isVisibleAlpha(1.0))

    print("window parsing bounds, rounding, pid narrowing, and alpha visibility checks passed")
  }
}
