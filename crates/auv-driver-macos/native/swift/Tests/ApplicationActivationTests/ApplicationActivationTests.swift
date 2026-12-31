import ApplicationActivation
import ApplicationServices
import XCTest

final class ApplicationActivationTests: XCTestCase {
  // ROOT CAUSE:
  //
  // A delayed focus transition or transient AX error used to send Reopen
  // after 250 ms, which could create an unwanted window or Open panel.
  func testSlowWindowedActivationIsLeftToForegroundVerification() {
    XCTAssertFalse(shouldReopenAfterAXSuccess(frontmost: .value(false), windowPresence: .hasWindow))
    XCTAssertFalse(shouldReopenAfterAXSuccess(frontmost: .value(true), windowPresence: .empty))
  }

  func testUnconfirmedFocusOrWindowPresenceCannotTriggerReopen() {
    XCTAssertFalse(shouldReopenAfterAXSuccess(frontmost: .failed(.cannotComplete), windowPresence: .empty))
    XCTAssertFalse(shouldReopenAfterAXSuccess(frontmost: .value(false), windowPresence: .unknown))
  }

  private func inspect(_ roles: [String?], bundle: String = "COM.APPLE.FINDER") -> AXWindowPresence {
    let start = 100.0
    return inspectAxWindowPresence(childCount: roles.count, bundleIdentifier: bundle,
                                   deadline: start + 0.5, now: { start }) { index, _ in roles[index] }
  }

  // ROOT CAUSE:
  //
  // Only Finder's desktop is a known non-window. Ignoring every unfamiliar
  // role could send Reopen to an app with an existing window.
  func testFinderDesktopIsTheOnlyScrollAreaIgnoredForReopen() {
    XCTAssertEqual(inspect(["AXScrollArea"]), .empty)
    XCTAssertEqual(inspect(["AXScrollArea", "AXWindow"]), .hasWindow)
    XCTAssertEqual(inspect(["AXScrollArea", nil]), .unknown)
    XCTAssertTrue(shouldReopenAfterAXSuccess(frontmost: .value(false), windowPresence: inspect(["AXScrollArea"])))
    for presence in [inspect(["AXUnknown"]), inspect(["CustomRole"]), inspect(["AXScrollArea"], bundle: "org.example.app")] {
      XCTAssertEqual(presence, .unknown)
      XCTAssertFalse(shouldReopenAfterAXSuccess(frontmost: .value(false), windowPresence: presence))
    }
  }

  // ROOT CAUSE:
  //
  // Reading every child's role with a fresh timeout could stall the driver
  // long after one window or an unreadable role had already ruled out Reopen.
  func testRoleInspectionStopsAtFirstWindowOrUnknownRole() {
    let start = 100.0
    for (role, expected): (String?, AXWindowPresence) in [("AXWindow", .hasWindow), (nil, .unknown), ("CustomRole", .unknown)] {
      var reads = 0
      let presence = inspectAxWindowPresence(childCount: 3, bundleIdentifier: "com.apple.finder",
                                             deadline: start + 0.5, now: { start }) { _, _ in
        reads += 1
        return role
      }
      XCTAssertEqual(presence, expected)
      XCTAssertEqual(reads, 1)
    }
  }

  func testRoleInspectionSharesOneDeadlineAcrossChildren() {
    var clock = 100.0
    let deadline = clock + 0.5
    var budgets: [TimeInterval] = []
    let presence = inspectAxWindowPresence(childCount: 3, bundleIdentifier: "com.apple.finder",
                                           deadline: deadline, now: { clock }) { _, remaining in
      budgets.append(remaining)
      clock += 0.25
      return "AXScrollArea"
    }
    XCTAssertEqual(budgets, [0.5, 0.25])
    XCTAssertEqual(presence, .unknown)
  }

  // ROOT CAUSE:
  //
  // Clamping a nearly exhausted budget to 50 ms let the last AX read
  // exceed the shared deadline.
  func testNoRoleReadWhenLessThanTheMinimumTimeoutRemains() {
    for remaining in [0.01, 0.001] {
      let presence = inspectAxWindowPresence(childCount: 1, bundleIdentifier: "com.apple.finder",
                                             deadline: 100.0 + remaining, now: { 100.0 }) { _, _ in
        XCTFail("insufficient budget for a role read")
        return "AXScrollArea"
      }
      XCTAssertEqual(presence, .unknown)
    }
  }

  func testConfirmedInactiveWindowlessAppCanReopen() {
    XCTAssertTrue(shouldReopenAfterAXSuccess(frontmost: .value(false), windowPresence: .empty))
  }

  // ROOT CAUSE:
  //
  // Comparing bundle identifiers literally could hide every running
  // instance from a caller using a different spelling of the same id.
  func testBundleLookupMatchesSingleInstanceIgnoringCase() {
    XCTAssertTrue(matchesBundleIdentifier("com.apple.TextEdit", requested: "com.apple.textedit"))
    XCTAssertFalse(matchesBundleIdentifier("com.apple.TextEdit.helper", requested: "com.apple.textedit"))
    XCTAssertFalse(matchesBundleIdentifier(nil, requested: "com.apple.textedit"))
  }

  func testBundleLookupPreservesMultipleMatchingInstances() {
    let instances = [11: "com.apple.TextEdit", 22: "com.apple.TextEdit", 33: "com.apple.Preview"]
    let matches = instances.filter { matchesBundleIdentifier($0.value, requested: "com.apple.textedit") }
    XCTAssertEqual(Set(matches.keys), [11, 22])
  }

  // ROOT CAUSE:
  //
  // A timed-out AX write may already have reached the app. Retrying it
  // via LaunchServices could open another window or document panel.
  func testUncertainWriteNeverReopensEvenForWindowlessApps() {
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.cannotComplete), frontmost: .value(true), windowPresence: .empty), .activated)
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.cannotComplete), frontmost: .value(false), windowPresence: .empty), .fail(.cannotComplete))
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.cannotComplete), frontmost: .failed(.cannotComplete), windowPresence: .unknown), .fail(.cannotComplete))
  }

  func testSuccessfulWriteRequiresConfirmedInactiveWindowlessAppForReopen() {
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.success), frontmost: .value(false), windowPresence: .empty), .reopen)
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.success), frontmost: .value(false), windowPresence: .hasWindow), .activated)
    XCTAssertEqual(runningActivationNextStep(.writeReturned(.success), frontmost: .failed(.cannotComplete), windowPresence: .empty), .activated)
  }

  // ROOT CAUSE:
  //
  // An AX setup error or uncertain write used to reopen a running app,
  // even though neither established that AX had rejected activation.
  func testOnlyExplicitWriteRejectionsAllowReopen() {
    for error in [AXError.apiDisabled, .attributeUnsupported, .notImplemented] {
      XCTAssertEqual(runningActivationNextStep(.writeReturned(error), frontmost: .value(false), windowPresence: .hasWindow), .reopen)
      XCTAssertEqual(runningActivationNextStep(.timeoutSetupFailed(error), frontmost: .value(false), windowPresence: .empty), .fail(error))
    }
    for error in [AXError.failure, .invalidUIElement, .illegalArgument, .actionUnsupported] {
      XCTAssertEqual(runningActivationNextStep(.writeReturned(error), frontmost: .value(false), windowPresence: .empty), .fail(error))
    }
    XCTAssertEqual(runningActivationNextStep(.timeoutSetupFailed(.cannotComplete), frontmost: .value(true), windowPresence: .empty),
                   .fail(.cannotComplete))
  }

  // ROOT CAUSE:
  //
  // A resident workspace can keep naming the requested app after it has
  // lost focus. Verification requires a live AX observation.
  func testOnlyTrustedLiveFocusCanVerifyActivation() {
    func unexpectedRead() -> String? {
      XCTFail("do not query focus or use a cached match without AX permission")
      return "com.apple.TextEdit"
    }
    guard case .unavailable(let reason) = resolveLiveFrontmostBundleId(
      axTrusted: false, axFocusedBundleId: unexpectedRead(), targetAppConfirmedFrontmostBundleId: unexpectedRead()
    ) else {
      return XCTFail("untrusted focus must not verify activation")
    }
    XCTAssertTrue(reason.contains("Accessibility"))
  }

  // ROOT CAUSE:
  //
  // System-wide focus can persistently fail with -25204 even while the
  // unique target confirms AXFrontmost. A live system result still wins.
  func testTargetConfirmationOnlyFillsMissingSystemFocus() {
    var reads = 0
    func confirmedTarget() -> String? {
      reads += 1
      return "com.apple.TextEdit"
    }
    let other = resolveLiveFrontmostBundleId(
      axTrusted: true, axFocusedBundleId: "com.apple.finder", targetAppConfirmedFrontmostBundleId: confirmedTarget())
    XCTAssertEqual(other, .live("com.apple.finder"))
    XCTAssertEqual(reads, 0)
    for missing: String? in [nil, "  "] {
      let observed = resolveLiveFrontmostBundleId(
        axTrusted: true, axFocusedBundleId: missing, targetAppConfirmedFrontmostBundleId: confirmedTarget())
      XCTAssertEqual(observed, .live("com.apple.TextEdit"))
    }
    XCTAssertEqual(reads, 2)
  }

  // ROOT CAUSE:
  //
  // During a focus switch AX may return cannotComplete (-25204) or no
  // value before the target becomes observable on the next live read.
  func testTrustedFocusGapsAreRetryableUntilLiveFocusReturns() {
    for missing: String? in [nil, "", "  "] {
      guard case .transientUnavailable(let reason) = resolveLiveFrontmostBundleId(
        axTrusted: true, axFocusedBundleId: missing, targetAppConfirmedFrontmostBundleId: nil
      ) else {
        return XCTFail("trusted focus gaps must be retryable")
      }
      XCTAssertTrue(reason.contains("AX focus"))
    }
    XCTAssertEqual(resolveLiveFrontmostBundleId(axTrusted: true, axFocusedBundleId: "com.apple.finder"), .live("com.apple.finder"))
  }

  // ROOT CAUSE:
  //
  // The live instance set can change while AX settles. Reopening by URL
  // could then launch a replacement or activate a different instance.
  func testReopenRequiresTheOriginalSoleRunningInstance() {
    XCTAssertEqual(verifyRunningReopenIdentity(expectedPID: 11, current: .unique(11)), .sameInstance)
    XCTAssertEqual(verifyRunningReopenIdentity(expectedPID: 11, current: .ambiguous), .ambiguous)
    XCTAssertEqual(verifyRunningReopenIdentity(expectedPID: 11, current: .none), .changed)
    XCTAssertEqual(verifyRunningReopenIdentity(expectedPID: 11, current: .unique(22)), .changed)
  }

  // ROOT CAUSE:
  //
  // Dropping a live candidate with an unreadable executable could turn
  // an uncertain lookup into permission to launch or reopen the wrong app.
  func testUnverifiedLiveCandidateBlocksLaunchAndReopen() {
    XCTAssertEqual(resolveBundleInstances([.unverifiedLive(22)]), .unverified(22))
    let current = resolveBundleInstances([.matched(11), .unverifiedLive(22)])
    XCTAssertEqual(current, .unverified(22))
    XCTAssertEqual(verifyRunningReopenIdentity(expectedPID: 11, current: current), .unverified(22))
    XCTAssertEqual(resolveBundleInstances([.matched(11), .matched(22), .unverifiedLive(33)]), .unverified(33))
  }

  func testVerifiedInstancesDeduplicateWorkspaceAndCacheEntries() {
    XCTAssertEqual(resolveBundleInstances([.notMatching]), .none)
    XCTAssertEqual(resolveBundleInstances([.matched(11), .notMatching, .matched(11)]), .unique(11))
    XCTAssertEqual(resolveBundleInstances([.matched(11), .matched(22)]), .ambiguous)
  }
}
