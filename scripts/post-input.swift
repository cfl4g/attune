// Posts scroll-wheel and click events to one app's window, as the person
// would: the meeting probe's person, who scrolls the transcript and clicks
// Jump to latest (scripts/meeting-probe). The events go through the window
// server (the session event tap), as Rune's own macOS tests post theirs:
// events posted to a process alone never reach its windows. So that nothing
// lands in another app, each event is posted only while the app's window is
// the topmost window under its point, and the pointer goes back where it
// was after each click.
//
//   post-input PID HEIGHT STEP...
//
// HEIGHT is the window's content height in points (the content sits at the
// bottom of the window's frame, below any title bar). Steps, in order:
//
//   wait SECONDS
//   scroll X Y DY COUNT   COUNT wheel events of DY points, 8 ms apart
//                         (positive DY scrolls toward the top)
//   click X Y             mouse down, 50 ms, mouse up
//   drag X Y DX DY        mouse down, 20 moves to DX DY points away over
//                         0.4 s, mouse up; prints the window's frame after
//
// X and Y are points in the window's content from its top left. Each step
// prints the time it posted; the window's frame is printed first.
import AppKit
import CoreGraphics

func fail(_ message: String) -> Never {
    FileHandle.standardError.write("post-input: \(message)\n".data(using: .utf8)!)
    exit(2)
}

let args = CommandLine.arguments
guard args.count >= 3, let pid = pid_t(args[1]), let height = Double(args[2]) else {
    fail("usage: post-input PID HEIGHT STEP...")
}

/// The process's largest on-screen window: its number, and its frame in
/// global points from the top left.
func appWindow(of pid: pid_t) -> (Int64, CGRect)? {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    return windows
        .filter { ($0[kCGWindowOwnerPID as String] as? pid_t) == pid && ($0[kCGWindowLayer as String] as? Int) == 0 }
        .compactMap { info -> (Int64, CGRect)? in
            guard let bounds = info[kCGWindowBounds as String] as? NSDictionary,
                  let rect = CGRect(dictionaryRepresentation: bounds),
                  let number = info[kCGWindowNumber as String] as? Int64 else { return nil }
            return (number, rect)
        }
        .max { $0.1.width * $0.1.height < $1.1.width * $1.1.height }
}

guard let (number, window) = appWindow(of: pid) else { fail("process \(pid) has no window on screen") }
let content = CGPoint(x: window.minX, y: window.maxY - height)
print("window \(window), content from \(content)")
// Bring the app forward, so its window is the one under the points.
NSRunningApplication(processIdentifier: pid)?.activate()
Thread.sleep(forTimeInterval: 0.5)

func point(_ x: String, _ y: String) -> CGPoint {
    guard let x = Double(x), let y = Double(y) else { fail("not a point: \(x) \(y)") }
    return CGPoint(x: content.x + x, y: content.y + y)
}

/// The number of the topmost ordinary window under `point`.
func topmost(at point: CGPoint) -> Int64? {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    // Front to back.
    for info in windows where (info[kCGWindowLayer as String] as? Int) == 0 {
        guard let bounds = info[kCGWindowBounds as String] as? NSDictionary,
              let rect = CGRect(dictionaryRepresentation: bounds), rect.contains(point) else { continue }
        return info[kCGWindowNumber as String] as? Int64
    }
    return nil
}

/// Posts `event` at `point` through the window server, only while the app's
/// window is the one there.
func post(_ event: CGEvent?, at point: CGPoint) {
    guard let event else { fail("could not make an event") }
    guard topmost(at: point) == number else {
        fail("another window covers the app's window at \(point); nothing posted")
    }
    event.location = point
    event.post(tap: .cgSessionEventTap)
}

/// Where the pointer is now.
func pointer() -> CGPoint? {
    CGEvent(source: nil)?.location
}

func stamp(_ what: String) {
    print(String(format: "%.3f %@", ProcessInfo.processInfo.systemUptime, what))
    fflush(stdout)
}

var steps = Array(args.dropFirst(3))
while !steps.isEmpty {
    let step = steps.removeFirst()
    switch step {
    case "wait":
        guard let seconds = Double(steps.removeFirst()) else { fail("wait SECONDS") }
        Thread.sleep(forTimeInterval: seconds)
    case "scroll":
        let at = point(steps.removeFirst(), steps.removeFirst())
        guard let dy = Int32(steps.removeFirst()), let count = Int(steps.removeFirst()) else {
            fail("scroll X Y DY COUNT")
        }
        stamp("scroll \(dy) x \(count)")
        let was = pointer()
        // Scroll events go to the window under the pointer.
        post(CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: at, mouseButton: .left), at: at)
        for _ in 0..<count {
            let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: dy, wheel2: 0, wheel3: 0)
            post(event, at: at)
            Thread.sleep(forTimeInterval: 0.008)
        }
        if let was { CGWarpMouseCursorPosition(was) }
    case "click":
        let at = point(steps.removeFirst(), steps.removeFirst())
        let was = pointer()
        stamp("click")
        post(CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: at, mouseButton: .left), at: at)
        Thread.sleep(forTimeInterval: 0.05)
        post(CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: at, mouseButton: .left), at: at)
        if let was { CGWarpMouseCursorPosition(was) }
    case "drag":
        // From where the window is now: an earlier drag may have moved it.
        guard let (_, now) = appWindow(of: pid) else { fail("the window has gone") }
        let from = point(steps.removeFirst(), steps.removeFirst())
        let at = CGPoint(x: from.x - window.minX + now.minX, y: from.y - window.minY + now.minY)
        guard let dx = Double(steps.removeFirst()), let dy = Double(steps.removeFirst()) else {
            fail("drag X Y DX DY")
        }
        let was = pointer()
        stamp("drag")
        post(CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: at, mouseButton: .left), at: at)
        // The moves and the release go to the window the press went to,
        // wherever it is by then.
        let to = { (f: Double) in CGPoint(x: at.x + dx * f, y: at.y + dy * f) }
        for i in 1...20 {
            Thread.sleep(forTimeInterval: 0.02)
            CGEvent(mouseEventSource: nil, mouseType: .leftMouseDragged, mouseCursorPosition: to(Double(i) / 20), mouseButton: .left)?
                .post(tap: .cgSessionEventTap)
        }
        CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: to(1), mouseButton: .left)?
            .post(tap: .cgSessionEventTap)
        Thread.sleep(forTimeInterval: 0.3)
        print("window \(appWindow(of: pid).map { "\($0.1)" } ?? "gone")")
        if let was { CGWarpMouseCursorPosition(was) }
    default:
        fail("unknown step \(step)")
    }
}
