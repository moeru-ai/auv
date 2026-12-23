import AppKit
import Darwin
import WebKit

setbuf(stdout, nil)
let app = NSApplication.shared
let previous = NSWorkspace.shared.frontmostApplication
var ready = false

final class Target: NSObject, WKScriptMessageHandler {
  @objc func clicked() { print("native") }

  func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
    let receipt = message.body as! String
    if receipt == "loaded" {
      // Let a pending launch activation arrive before checking the state.
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.5, execute: reportReadyWhenInactive)
    } else {
      print(receipt)
    }
  }
}

app.setActivationPolicy(.accessory)
let window = NSWindow(
  contentRect: NSRect(x: 100, y: 100, width: 480, height: 360),
  styleMask: [.titled, .resizable], backing: .buffered, defer: false
)
window.title = "AUV background click receiver"

// macOS can activate this receiver when its parent app is frontmost. Return
// activation first, so that every click tests an inactive app.
func reportReadyWhenInactive() {
  if app.isActive {
    if let previous, previous != .current {
      if #available(macOS 14.0, *) {
        app.yieldActivation(to: previous)
        previous.activate(from: .current)
      } else {
        previous.activate(options: [])
      }
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: reportReadyWhenInactive)
    return
  }
  ready = true
  print("ready \(window.windowNumber)")
}

let center = NotificationCenter.default
let observers = [
  center.addObserver(forName: NSApplication.didBecomeActiveNotification, object: app, queue: nil) { _ in
    if ready { print("active") }
  },
  center.addObserver(forName: NSApplication.didResignActiveNotification, object: app, queue: nil) { _ in
    if ready { print("inactive") }
  },
]

let target = Target()
let config = WKWebViewConfiguration()
config.userContentController.add(target, name: "receipt")
let web = WKWebView(frame: window.contentView!.bounds, configuration: config)
window.contentView!.addSubview(web)
web.loadHTMLString("""
  <button style="position:absolute;left:30px;top:30px;width:140px;height:40px"
    onclick="webkit.messageHandlers.receipt.postMessage('web')"
    oncontextmenu="event.preventDefault(); webkit.messageHandlers.receipt.postMessage('web-right')">Click</button>
  <script>window.onload = () => webkit.messageHandlers.receipt.postMessage('loaded')</script>
  """, baseURL: nil)
let button = NSButton(title: "Click", target: target, action: #selector(Target.clicked))
button.frame = NSRect(x: 30, y: 150, width: 140, height: 32)
window.contentView!.addSubview(button)
window.animationBehavior = .none
window.orderFront(nil)
DispatchQueue.main.asyncAfter(deadline: .now() + 60) { app.terminate(nil) }
app.run()
