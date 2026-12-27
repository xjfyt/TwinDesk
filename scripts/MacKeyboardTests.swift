// TwinDesk — GPL-3.0, see LICENSE.
// Adapted from Rishabh Sharma's regression tests in InukaAsith/TwinDesk 6d5505a1.
// Pure routing checks only. Never capture or inject keyboard events during builds.
@main
struct MacKeyboardTests {
  static func main() {
    // An autorepeat can reach the peer after the original press was recorded here.
    for key: UInt16 in [0x00, 0x3B, 0x3E] { // A, left Control, right Control
      precondition(keyReleaseRoute(keyVK: key, localDown: [key], remoteDown: []) == .local)
      precondition(keyReleaseRoute(keyVK: key, localDown: [], remoteDown: [key]) == .remote)
      precondition(keyReleaseRoute(keyVK: key, localDown: [key], remoteDown: [key]) == .remote)
      precondition(keyReleaseRoute(keyVK: key, localDown: [key], remoteDown: [],
                                   deferredKeys: [key]) == .deferred)
      precondition(keyReleaseRoute(keyVK: key, localDown: [key], remoteDown: [key],
                                   deferredKeys: [key]) == .deferred)
      precondition(keyReleaseRoute(keyVK: key, localDown: [], remoteDown: []) == nil)
      precondition(keyReleaseRoute(keyVK: key, localDown: [1], remoteDown: [2],
                                   deferredKeys: [3]) == nil)
    }
    print("macOS key release routing: ok")
  }
}
