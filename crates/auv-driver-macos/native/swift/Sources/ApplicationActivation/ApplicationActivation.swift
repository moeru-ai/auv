import ApplicationServices
import Foundation

public func matchesBundleIdentifier(_ candidate: String?, requested: String) -> Bool {
  candidate?.caseInsensitiveCompare(requested) == .orderedSame
}

public enum AXBooleanRead {
  case value(Bool)
  case failed(AXError)
}

public enum AXWindowPresence: Equatable {
  case empty
  case hasWindow
  case unknown
}

public func inspectAxWindowPresence(
  childCount: Int,
  bundleIdentifier: String,
  deadline: TimeInterval,
  now: () -> TimeInterval,
  readRole: (Int, TimeInterval) -> String?
) -> AXWindowPresence {
  let finder = matchesBundleIdentifier(bundleIdentifier, requested: "com.apple.finder")
  for index in 0..<childCount {
    let remaining = deadline - now()
    // Skip the read if even the minimum AX timeout would exceed the budget.
    guard remaining >= 0.05, let role = readRole(index, remaining) else { return .unknown }
    if role == (kAXWindowRole as String) { return .hasWindow }
    // NOTICE: Finder includes its desktop as an AXScrollArea in AXWindows.
    guard finder && role == (kAXScrollAreaRole as String) else { return .unknown }
  }
  return now() < deadline ? .empty : .unknown
}

public func shouldReopenAfterAXSuccess(frontmost: AXBooleanRead, windowPresence: @autoclosure () -> AXWindowPresence) -> Bool {
  guard case .value(false) = frontmost else { return false }
  return windowPresence() == .empty
}

public enum LiveFrontmostObservation: Equatable {
  case live(String)
  case transientUnavailable(String)
  case unavailable(String)
}

public func resolveLiveFrontmostBundleId(
  axTrusted: Bool,
  axFocusedBundleId: @autoclosure () -> String?,
  targetAppConfirmedFrontmostBundleId: @autoclosure () -> String? = nil
) -> LiveFrontmostObservation {
  guard axTrusted else { return .unavailable("Accessibility permission is required to verify foreground activation") }
  if let id = axFocusedBundleId()?.trimmingCharacters(in: .whitespacesAndNewlines), !id.isEmpty {
    return .live(id)
  }
  if let id = targetAppConfirmedFrontmostBundleId()?.trimmingCharacters(in: .whitespacesAndNewlines), !id.isEmpty {
    return .live(id)
  }
  return .transientUnavailable("live AX focus did not identify a frontmost application bundle id")
}

public enum AXFrontmostAttempt: Equatable {
  case timeoutSetupFailed(AXError)
  case writeReturned(AXError)
}

public enum RunningActivationNextStep: Equatable {
  case activated
  case reopen
  case fail(AXError)
}

public func runningActivationNextStep(
  _ attempt: AXFrontmostAttempt,
  frontmost: @autoclosure () -> AXBooleanRead,
  windowPresence: @autoclosure () -> AXWindowPresence
) -> RunningActivationNextStep {
  switch attempt {
  case .timeoutSetupFailed(let error):
    return .fail(error)
  case .writeReturned(.success):
    return shouldReopenAfterAXSuccess(frontmost: frontmost(), windowPresence: windowPresence()) ? .reopen : .activated
  case .writeReturned(.cannotComplete):
    // NOTICE: Delivery is uncertain. Reopen could duplicate a pending write.
    if case .value(true) = frontmost() { return .activated }
    return .fail(.cannotComplete)
  case .writeReturned(.apiDisabled), .writeReturned(.attributeUnsupported), .writeReturned(.notImplemented):
    // NOTICE: Only explicit rejections allow LaunchServices to handle activation
    // when AX is unsupported or Accessibility access is disabled.
    return .reopen
  case .writeReturned(let error):
    return .fail(error)
  }
}

public enum ProcessMatchVerification: Equatable {
  case matched(Int32)
  case notMatching
  case unverifiedLive(Int32)
}

public enum BundleInstanceResolution: Equatable {
  case none
  case unique(Int32)
  case ambiguous
  case unverified(Int32)
}

public func resolveBundleInstances(_ candidates: [ProcessMatchVerification]) -> BundleInstanceResolution {
  var matches = Set<Int32>()
  for candidate in candidates {
    switch candidate {
    case .unverifiedLive(let pid): return .unverified(pid)
    case .matched(let pid): matches.insert(pid)
    case .notMatching: continue
    }
  }
  guard let pid = matches.first else { return .none }
  return matches.count == 1 ? .unique(pid) : .ambiguous
}

public enum RunningReopenIdentity: Equatable {
  case sameInstance
  case ambiguous
  case changed
  case unverified(Int32)
}

public func verifyRunningReopenIdentity(expectedPID: Int32, current: BundleInstanceResolution) -> RunningReopenIdentity {
  switch current {
  case .unverified(let pid): return .unverified(pid)
  case .ambiguous: return .ambiguous
  case .unique(expectedPID): return .sameInstance
  case .none, .unique: return .changed
  }
}
