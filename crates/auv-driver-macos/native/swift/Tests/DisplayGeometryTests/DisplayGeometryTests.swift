import CoreGraphics
import XCTest
import DisplayGeometry

final class DisplayGeometryTests: XCTestCase {
  private let primary = CGRect(x: 0, y: 0, width: 1440, height: 900)
  private let secondary = CGRect(x: -1000, y: -200, width: 1000, height: 800)
  private let menu = CGRect(x: -1000, y: -200, width: 1000, height: 30)
  private let bottom = CGRect(x: -700, y: 540, width: 400, height: 55)

  func testEachDisplayReservesOnlyItsOwnTopMenuBand() {
    let menus = [menu, CGRect(x: 0, y: 0, width: 1440, height: 24), CGRect(x: 0, y: 50, width: 1440, height: 30)]
    XCTAssertEqual(
      visibleDisplayFrame(primary, menus: menus, dock: nil, orientation: "bottom", autohide: true),
      CGRect(x: 0, y: 24, width: 1440, height: 876))
    XCTAssertEqual(
      visibleDisplayFrame(secondary, menus: menus, dock: nil, orientation: "bottom", autohide: true),
      CGRect(x: -1000, y: -170, width: 1000, height: 770))
  }

  func testFloatingBottomDockReservesGapOnlyOnSecondaryDisplay() {
    XCTAssertEqual(visibleDisplayFrame(primary, menus: [menu], dock: bottom, orientation: "bottom", autohide: false), primary)
    XCTAssertEqual(
      visibleDisplayFrame(secondary, menus: [menu], dock: bottom, orientation: "bottom", autohide: false),
      CGRect(x: -1000, y: -170, width: 1000, height: 710))
  }

  func testSideDocksIncludeDistanceToScreenEdge() {
    let left = CGRect(x: -995, y: 0, width: 55, height: 400)
    let right = left.offsetBy(dx: 935, dy: 0)
    XCTAssertEqual(
      visibleDisplayFrame(secondary, menus: [menu], dock: left, orientation: "left", autohide: false),
      CGRect(x: -940, y: -170, width: 940, height: 770))
    XCTAssertEqual(
      visibleDisplayFrame(secondary, menus: [menu], dock: right, orientation: "right", autohide: false),
      CGRect(x: -1000, y: -170, width: 940, height: 770))
  }

  // ROOT CAUSE:
  //
  // A missing AXList was treated as an autohidden Dock, allowing a
  // maximized window to cover the visible Dock when AX was unavailable.
  func testMissingDockIsUnknownUnlessAutohideIsEnabled() {
    XCTAssertNil(visibleDisplayFrame(secondary, menus: [menu], dock: nil, orientation: "bottom", autohide: false))
    XCTAssertEqual(visibleDisplayFrame(secondary, menus: [], dock: nil, orientation: "bottom", autohide: true), secondary)
    XCTAssertEqual(visibleDisplayFrame(secondary, menus: [], dock: bottom, orientation: "bottom", autohide: true), secondary)
  }

  // ROOT CAUSE:
  //
  // A failed WindowServer query previously looked like a successful query
  // with no menu bands and could authorize a maximize across the menu bar.
  func testFailedMenuProbeLeavesWorkAreaUnknown() {
    XCTAssertNil(visibleDisplayFrame(primary, menus: nil, dock: nil, orientation: "bottom", autohide: true))
    XCTAssertEqual(visibleDisplayFrame(primary, menus: [], dock: nil, orientation: "bottom", autohide: true), primary)
  }

  func testCocoaConversionUsesPrimaryHeightAndGlobalBottomEdge() {
    let workArea = CGRect(x: -1000, y: -170, width: 1000, height: 710)
    XCTAssertEqual(cocoaFrame(workArea, primaryHeight: primary.height), CGRect(x: -1000, y: 360, width: 1000, height: 710))
  }

  // ROOT CAUSE:
  //
  // Dropping a malformed menu record made a partial list look complete,
  // allowing maximize to cover a menu bar on another display.
  func testMalformedMenuBoundsInvalidateTheWholeProbe() {
    let missing: [String: Any] = [kCGWindowLayer as String: 24, kCGWindowOwnerName as String: "Window Server"]
    var valid = missing
    valid[kCGWindowBounds as String] = menu.dictionaryRepresentation
    var malformed = missing
    malformed[kCGWindowBounds as String] = ["X": 0]
    XCTAssertEqual(parseMenuBarFrames([[:], valid]), [menu])
    XCTAssertNil(parseMenuBarFrames([valid, missing]))
    XCTAssertNil(parseMenuBarFrames([valid, malformed]))
  }

  // ROOT CAUSE:
  //
  // WindowServer can omit the optional owner. Skipping that layer-24
  // record made an incomplete menu list authorize a full-height window.
  func testMenuLayerRequiresAnIdentifiableOwner() {
    let layer = kCGWindowLayer as String
    let owner = kCGWindowOwnerName as String
    let valid: [String: Any] = [layer: 24, owner: "Window Server", kCGWindowBounds as String: menu.dictionaryRepresentation]
    let missing: [String: Any] = [layer: 24]
    XCTAssertNil(parseMenuBarFrames([missing]))
    XCTAssertNil(parseMenuBarFrames([valid, missing]))
    XCTAssertNil(parseMenuBarFrames([[layer: 24, owner: ""]]))
    XCTAssertNil(parseMenuBarFrames([[layer: 24, owner: 42]]))
    XCTAssertEqual(parseMenuBarFrames([valid, [layer: 24, owner: "Control Center"], [layer: 23]]), [menu])
  }

  // ROOT CAUSE:
  //
  // Degenerate menu bounds and insets consuming the entire display could
  // leave a zero-sized work area eligible for a maximize write.
  func testEmptyMenuOrWorkAreaIsUnknown() {
    let record: [String: Any] = [kCGWindowLayer as String: 24, kCGWindowOwnerName as String: "Window Server",
                                 kCGWindowBounds as String: CGRect.zero.dictionaryRepresentation]
    XCTAssertNil(parseMenuBarFrames([record]))
    XCTAssertNil(visibleDisplayFrame(primary, menus: [primary], dock: nil, orientation: "bottom", autohide: true))
    for orientation in ["left", "right", "bottom"] {
      XCTAssertNil(visibleDisplayFrame(primary, menus: [], dock: primary, orientation: orientation, autohide: false))
    }
  }

  // ROOT CAUSE:
  //
  // Non-finite menu or Dock coordinates can bypass intersection checks.
  // A positive subpoint remainder can also encode as a zero-sized work area.
  func testNonFiniteInsetsDoNotAuthorizeMaximize() {
    for bad in [
      CGRect(x: CGFloat.nan, y: 0, width: 100, height: 30),
      CGRect(x: 0, y: CGFloat.infinity, width: 100, height: 30),
      CGRect(x: 0, y: 0, width: CGFloat.infinity, height: 30),
      CGRect(x: 0, y: 0, width: 100, height: CGFloat.nan)
    ] {
      let record: [String: Any] = [kCGWindowLayer as String: 24, kCGWindowOwnerName as String: "Window Server",
                                   kCGWindowBounds as String: bad.dictionaryRepresentation]
      XCTAssertNil(parseMenuBarFrames([record]))
      XCTAssertNil(visibleDisplayFrame(primary, menus: [bad], dock: nil, orientation: "bottom", autohide: true))
      XCTAssertNil(visibleDisplayFrame(primary, menus: [], dock: bad, orientation: "bottom", autohide: false))
    }
  }

  func testWorkAreaMustSurviveIntegerRounding() {
    let tallMenu = CGRect(x: 0, y: 0, width: primary.width, height: primary.height - 0.4)
    let wideDock = CGRect(x: 0, y: 0, width: primary.width - 0.4, height: primary.height)
    XCTAssertNil(visibleDisplayFrame(primary, menus: [tallMenu], dock: nil, orientation: "bottom", autohide: true))
    XCTAssertNil(visibleDisplayFrame(primary, menus: [], dock: wideDock, orientation: "left", autohide: false))
  }
}
