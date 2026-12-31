import CoreGraphics
import Foundation

private func validFrame(_ frame: CGRect) -> Bool {
  frame.origin.x.isFinite && frame.origin.y.isFinite &&
    frame.size.width.isFinite && frame.size.height.isFinite &&
    frame.size.width > 0 && frame.size.height > 0
}

public func parseMenuBarFrames(_ windows: [[String: Any]]) -> [CGRect]? {
  var frames: [CGRect] = []
  for window in windows {
    guard (window[kCGWindowLayer as String] as? NSNumber)?.intValue == 24 else { continue }
    guard let owner = window[kCGWindowOwnerName as String] as? String, !owner.isEmpty else { return nil }
    guard owner == "Window Server" else { continue }
    guard let bounds = window[kCGWindowBounds as String] as? NSDictionary,
          let frame = CGRect(dictionaryRepresentation: bounds),
          validFrame(frame) else { return nil }
    frames.append(frame)
  }
  return frames
}

public func cocoaFrame(_ frame: CGRect, primaryHeight: CGFloat) -> CGRect {
  CGRect(x: frame.minX, y: primaryHeight - frame.maxY, width: frame.width, height: frame.height)
}

// All inputs are in global CG points. Reserve the gap between a floating
// Dock and the screen edge too, but only on the screen hosting the Dock.
public func visibleDisplayFrame(
  _ bounds: CGRect, menus: [CGRect]?, dock: CGRect?, orientation: String, autohide: Bool
) -> CGRect? {
  guard validFrame(bounds), let menus, menus.allSatisfy(validFrame) else { return nil }
  // Unknown Dock geometry must never authorize a maximize under a visible Dock.
  if !autohide && dock.map(validFrame) != true { return nil }
  var frame = bounds
  for menu in menus where menu.minY <= bounds.minY && menu.maxY > bounds.minY && menu.intersects(bounds) {
    let top = min(bounds.maxY, max(frame.minY, menu.maxY))
    frame = CGRect(x: bounds.minX, y: top, width: bounds.width, height: bounds.maxY - top)
  }
  // NOTICE: on macOS 26+ the floating Glass Dock AXList can include a few
  // points of visual margin. Reserve its measured extent without guessing a correction.
  if !autohide, let dock, bounds.contains(CGPoint(x: dock.midX, y: dock.midY)) {
    switch orientation {
    case "left":
      frame.size.width = frame.maxX - dock.maxX
      frame.origin.x = dock.maxX
    case "right":
      frame.size.width = dock.minX - frame.minX
    default:
      frame.size.height = dock.minY - frame.minY
    }
  }
  guard validFrame(frame), frame.size.width.rounded() > 0, frame.size.height.rounded() > 0 else { return nil }
  return frame
}
