import AppKit
import Darwin

// A test-owned window for the live capture stream test: it redraws every
// display refresh, so ScreenCaptureKit has new content to deliver, and it
// resizes on request.
//
// stdout: `ready <CGWindowID>`, then `resized <width> <height>` per resize
// and `closed` once the window is closed.
// stdin: `resize <width> <height>` in points, or `close`.

setbuf(stdout, nil)

final class Animated: NSView {
  private var tick = 0

  override func draw(_ dirtyRect: NSRect) {
    let hue = CGFloat(tick % 120) / 120
    NSColor(hue: hue, saturation: 0.6, brightness: 0.9, alpha: 1).setFill()
    bounds.fill()
    NSColor.black.setFill()
    let x = CGFloat(tick % 60) / 60 * max(bounds.width - 40, 1)
    NSRect(x: x, y: bounds.midY - 20, width: 40, height: 40).fill()
  }

  func advance() {
    tick += 1
    needsDisplay = true
  }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSWindow(
  contentRect: NSRect(x: 120, y: 120, width: 480, height: 320),
  styleMask: [.titled, .resizable], backing: .buffered, defer: false)
window.title = "AUV capture stream fixture"
let view = Animated(frame: NSRect(x: 0, y: 0, width: 480, height: 320))
window.contentView = view
window.orderFrontRegardless()

let timer = Timer(timeInterval: 1.0 / 120.0, repeats: true) { _ in view.advance() }
RunLoop.main.add(timer, forMode: .common)

DispatchQueue.global().async {
  while let line = readLine() {
    let parts = line.split(separator: " ")
    if parts == ["close"] {
      DispatchQueue.main.async {
        timer.invalidate()
        window.close()
        print("closed")
      }
      continue
    }
    guard parts.count == 3, parts[0] == "resize", let width = Double(parts[1]), let height = Double(parts[2]) else { continue }
    DispatchQueue.main.async {
      // Keep the top-left corner where it is; AppKit frames grow upwards.
      var frame = window.frame
      let top = frame.maxY
      frame.size = window.frameRect(forContentRect: NSRect(x: 0, y: 0, width: width, height: height)).size
      frame.origin.y = top - frame.height
      window.setFrame(frame, display: true)
      print("resized \(Int(width)) \(Int(height))")
    }
  }
  // stdin closed: the test is gone.
  DispatchQueue.main.async { app.terminate(nil) }
}

print("ready \(window.windowNumber)")
// A failed test must not leave the window running indefinitely.
DispatchQueue.main.asyncAfter(deadline: .now() + 60) { app.terminate(nil) }
app.run()
