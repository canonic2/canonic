// Pointer, keyboard and capture helper for one host-issued grant.
// The manager's private stdin is the lifetime lease.
import AppKit
import ApplicationServices
import AVFoundation
import ScreenCaptureKit
import Darwin

typealias Object = [String: Any]
struct Refusal: Error {
    let code: String
    init(_ code: String) { self.code = code }
}

func uptime() -> Double { ProcessInfo.processInfo.systemUptime }
func tick() { RunLoop.main.run(until: Date().addingTimeInterval(0.01)) }
func pause(_ seconds: Double) { usleep(UInt32(seconds * 1_000_000)) }

/// Pump the main run loop until a framework callback reports back.
func wait(_ seconds: Double, _ done: () -> Bool) -> Bool {
    let until = uptime() + seconds
    while !done() && uptime() < until { tick() }
    return done()
}

func canonical(_ path: String) -> URL {
    guard let absolute = realpath(path, nil) else { return URL(fileURLWithPath: path) }
    defer { free(absolute) }
    return URL(fileURLWithPath: String(cString: absolute))
}

// MARK: Surfaces

struct Surface {
    let kind: String
    let id: UInt32
    let title: String
    let pid: pid_t?
    let rect: CGRect

    var object: Object {
        ["id": ["kind": kind, "id": id] as Object, "title": title, "pid": pid as Any? ?? NSNull(),
         "x": rect.minX, "y": rect.minY, "width": rect.width, "height": rect.height]
    }

    /// Keep the far edges inside the surface.
    func point(_ at: [Double]) -> CGPoint {
        CGPoint(x: rect.minX + min(at[0] * rect.width, rect.width - 1),
                y: rect.minY + min(at[1] * rect.height, rect.height - 1))
    }
}

func displays() throws -> [Surface] {
    var ids = [CGDirectDisplayID](repeating: 0, count: 32)
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(32, &ids, &count) == .success else { throw Refusal("INCONCLUSIVE") }
    return ids.prefix(Int(count)).map {
        Surface(kind: "display", id: $0, title: "", pid: nil, rect: CGDisplayBounds($0))
    }
}

/// Visible windows, front to back.
func windows(of pid: pid_t?) throws -> [Surface] {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                kCGNullWindowID) as? [Object] else {
        throw Refusal("INCONCLUSIVE")
    }
    let cursor = Int(CGWindowLevelForKey(.cursorWindow))
    return list.compactMap { info in
        // The drawn cursor belongs to this process and is no target.
        guard let owner = info[kCGWindowOwnerPID as String] as? pid_t, pid == nil || owner == pid,
              owner != getpid(),
              let id = info[kCGWindowNumber as String] as? UInt32,
              (info[kCGWindowLayer as String] as? Int ?? 0) < cursor,
              (info[kCGWindowAlpha as String] as? Double ?? 1) > 0,
              let bounds = info[kCGWindowBounds as String] as? NSDictionary,
              let rect = CGRect(dictionaryRepresentation: bounds as CFDictionary),
              rect.width >= 1, rect.height >= 1 else { return nil }
        return Surface(kind: "window", id: id, title: info[kCGWindowName as String] as? String ?? "",
                       pid: owner, rect: rect)
    }
}

/// The window that would receive a click here, skipping click-through overlays.
func receiver(_ point: CGPoint) -> UInt32 {
    let height = CGDisplayBounds(CGMainDisplayID()).height
    let number = NSWindow.windowNumber(at: NSPoint(x: point.x, y: height - point.y),
                                       belowWindowWithWindowNumber: 0)
    return UInt32(exactly: number) ?? 0
}

// MARK: Keyboard

/// USB HID usages to ANSI virtual key codes.
let keys: [UInt32: CGKeyCode] = {
    let letters: [CGKeyCode] = [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1,
                                17, 32, 9, 13, 7, 16, 6]
    let digits: [CGKeyCode] = [18, 19, 20, 21, 23, 22, 26, 28, 25, 29]
    let functions: [CGKeyCode] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111]
    var map: [UInt32: CGKeyCode] = [
        40: 36, 41: 53, 42: 51, 43: 48, 44: 49, 45: 27, 46: 24, 47: 33, 48: 30, 49: 42, 51: 41,
        52: 39, 53: 50, 54: 43, 55: 47, 56: 44, 74: 115, 75: 116, 76: 117, 77: 119, 78: 121,
        79: 124, 80: 123, 81: 125, 82: 126]
    for (i, code) in letters.enumerated() { map[UInt32(4 + i)] = code }
    for (i, code) in digits.enumerated() { map[UInt32(30 + i)] = code }
    for (i, code) in functions.enumerated() { map[UInt32(58 + i)] = code }
    return map
}()

func flags(_ bits: UInt32) -> CGEventFlags {
    var result: CGEventFlags = []
    if bits & 1 != 0 { result.insert(.maskShift) }
    if bits & 2 != 0 { result.insert(.maskControl) }
    if bits & 4 != 0 { result.insert(.maskAlternate) }
    if bits & 8 != 0 { result.insert(.maskCommand) }
    return result
}

// MARK: Capture

/// One stream writing one file. Callbacks set state on the main run loop.
final class Recorder: NSObject, SCStreamDelegate, SCRecordingOutputDelegate {
    let file: URL
    let limit: Double
    /// Off the main thread, so a long action or an idle manager cannot extend a recording.
    let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .global())
    var stream: SCStream?
    var began = false
    var failed = false
    var stopped = false
    var duration: Double?

    init(file: URL, limit: Double) {
        self.file = file
        self.limit = limit
        super.init()
        // Releasing a timer that never ran is an error, so start it without a deadline.
        timer.schedule(deadline: .distantFuture)
        timer.resume()
    }

    func start(_ filter: SCContentFilter, _ config: SCStreamConfiguration) throws {
        let settings = SCRecordingOutputConfiguration()
        settings.outputURL = file
        settings.outputFileType = .mp4
        // Some Macs offer no other codec here.
        settings.videoCodecType = .h264
        let stream = SCStream(filter: filter, configuration: config, delegate: self)
        try stream.addRecordingOutput(SCRecordingOutput(configuration: settings, delegate: self))
        self.stream = stream
        timer.setEventHandler { [weak stream] in stream?.stopCapture { _ in } }
        stream.startCapture { error in
            if error != nil { DispatchQueue.main.async { self.failed = true } }
        }
        guard wait(5, { self.began || self.failed }), !failed else {
            _ = stop()
            throw Refusal("RECORDING_FAILED")
        }
    }

    var finished: Bool { stream == nil || duration != nil || failed }
    /// The system confirmed the end, so nothing is left to stop.
    var settled: Bool { finished || stopped }

    /// Stopping a stream that already ended has no effect.
    func stop() -> Bool {
        stream?.stopCapture { _ in }
        return wait(8, { self.finished }) && !failed
    }

    func clip() throws -> Object {
        guard stop(), let duration,
              let size = try? FileManager.default.attributesOfItem(atPath: file.path)[.size] as? UInt64,
              size > 0 else { throw Refusal("RECORDING_FAILED") }
        return ["duration_ms": UInt64(max(0, duration) * 1000), "bytes": size]
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        // The file can still be finalized after the system ends a stream.
        DispatchQueue.main.async { self.stopped = true }
    }
    func recordingOutputDidStartRecording(_ output: SCRecordingOutput) {
        // Set here, so a start that arrives too late for its caller is still bounded.
        timer.schedule(deadline: .now() + limit, leeway: .milliseconds(50))
        DispatchQueue.main.async { self.began = true }
    }
    func recordingOutputDidFinishRecording(_ output: SCRecordingOutput) {
        let seconds = output.recordedDuration.seconds
        DispatchQueue.main.async { self.duration = seconds.isFinite ? seconds : 0 }
    }
    func recordingOutput(_ output: SCRecordingOutput, didFailWithError error: Error) {
        DispatchQueue.main.async { self.failed = true }
    }
}

// MARK: Grant

final class Controller {
    var lease: FileHandle?
    var delivery = "none"
    var capture = "none"
    /// Granted sound, added to every recording and live stream.
    var sound = (system: false, microphone: false)
    /// Set once for an application scope. Without it, the scope is the whole desktop.
    var binding: (app: NSRunningApplication, bundle: Bundle)?
    var budget = 0.0
    /// When the current input must be over, so the manager still hears about it.
    var deadline = 0.0
    var listed: [Surface] = []
    var recorder: Recorder?
    var streamer: Streamer?
    var source: CGEventSource?
    var observer: NSObjectProtocol?
    var activated = false
    var cursor: Cursor?
    /// Where isolated input last pointed. Shared input uses the operator's pointer.
    var place: CGPoint?
    /// Until this time, isolated input is blamed when its application activates.
    var blame = 0.0
    /// Private ways to reach a background window, when the host asked for them.
    var background: Background?

    func open(_ message: Object) throws -> Bool {
        guard lease == nil, let access = message["access"] as? Object,
              let leasePath = message["lease"] as? String,
              let timeout = message["timeout_ms"] as? Double, timeout > 0,
              let scope = access["scope"] as? Object, let kind = scope["kind"] as? String,
              let input = access["input"] as? String, ["none", "isolated", "shared"].contains(input),
              let capture = access["capture"] as? String,
              ["none", "screenshot", "recording"].contains(capture),
              let sound = access["sound"] as? Object, let system = sound["system"] as? Bool,
              let microphone = sound["microphone"] as? Bool, capture == "recording" || !(system || microphone),
              kind == "desktop" ? input != "isolated" : kind == "application"
        else { throw Refusal("INVALID_ARGUMENT") }
        if kind == "application" {
            guard let path = scope["path"] as? String, let id = scope["application"] as? String,
                  let bundle = Bundle(url: canonical(path)), bundle.bundleIdentifier == id,
                  let pid = scope["pid"] as? Int32, pid > 0 else { throw Refusal("INVALID_ARGUMENT") }
            guard let running = NSRunningApplication(processIdentifier: pid), matches(running, bundle) else {
                throw Refusal("STALE_TARGET")
            }
            // The system attributes sound to whatever launched a process. Without its own
            // launch record, this application's sound includes that of its siblings.
            guard !system || running.launchDate != nil else { throw Refusal("CAPABILITY_UNAVAILABLE") }
            binding = (running, bundle)
        }
        let fd = Darwin.open(leasePath, O_RDWR | O_CREAT | O_EXLOCK | O_NONBLOCK | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Refusal(errno == EWOULDBLOCK ? "TARGET_BUSY" : "LEASE_UNAVAILABLE") }
        lease = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard input == "none" || AXIsProcessTrusted(),
              capture == "none" || CGPreflightScreenCaptureAccess(),
              !microphone || AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
        else { throw Refusal("PERMISSION_DENIED") }
        budget = timeout / 1000 * 0.85
        delivery = input
        self.capture = capture
        self.sound = (system, microphone)
        source = CGEventSource(stateID: input == "shared" ? .hidSystemState : .privateState)
        if input == "isolated" { monitor() }
        return true
    }

    /// Isolated input must not take the operator's focus, even briefly or late.
    func monitor() {
        observer = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            guard let self, uptime() < self.blame,
                  let other = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication,
                  other.processIdentifier == self.binding?.app.processIdentifier else { return }
            self.activated = true
        }
    }

    /// Notice a late activation while no request is waiting.
    func idle() {
        while uptime() < blame {
            var item = pollfd(fd: STDIN_FILENO, events: Int16(POLLIN), revents: 0)
            if poll(&item, 1, 0) != 0 { return }
            tick()
        }
    }

    func matches(_ current: NSRunningApplication, _ target: Bundle) -> Bool {
        guard !current.isTerminated, current.bundleIdentifier == target.bundleIdentifier,
              let url = current.bundleURL, canonical(url.path) == canonical(target.bundleURL.path),
              let file = current.executableURL, let expected = target.executableURL else { return false }
        return canonical(file.path) == canonical(expected.path)
    }

    /// The bound process, or nil for the whole desktop.
    func bound() throws -> pid_t? {
        guard let (app, bundle) = binding else { return nil }
        tick()
        guard !app.isTerminated,
              let current = NSRunningApplication(processIdentifier: app.processIdentifier),
              matches(current, bundle) else { throw Refusal("TARGET_EXITED") }
        return app.processIdentifier
    }

    func frontmost() -> pid_t? {
        tick()
        return NSWorkspace.shared.frontmostApplication?.processIdentifier
    }

    /// Refuse a surface that moved, resized or disappeared since the latest list.
    func surface(_ value: Any?, _ pid: pid_t?) throws -> Surface {
        guard let value = value as? Object, let kind = value["kind"] as? String,
              let id = value["id"] as? UInt32 else { throw Refusal("INVALID_ARGUMENT") }
        let current = kind == "display" ? try displays() : try windows(of: pid)
        guard let known = listed.first(where: { $0.kind == kind && $0.id == id }),
              let fresh = current.first(where: { $0.id == id }),
              fresh.rect == known.rect, fresh.pid == known.pid else { throw Refusal("STALE_ELEMENT") }
        return fresh
    }

    // MARK: Input

    /// Post to one process, or to the whole desktop with shared delivery.
    func post(_ event: CGEvent, to pid: pid_t?) throws {
        if delivery == "isolated" { blame = .infinity }
        if let pid {
            event.postToPid(pid)
        } else {
            guard delivery == "shared" else { throw Refusal("CAPABILITY_UNAVAILABLE") }
            event.post(tap: .cghidEventTap)
        }
    }

    /// Whether the shared pointer is still over the granted application.
    func inside(_ point: CGPoint, _ pid: pid_t?) -> Bool {
        guard delivery == "shared", let pid else { return true }
        let hit = receiver(point)
        return (try? windows(of: pid).contains(where: { $0.id == hit })) ?? false
    }

    /// Find the window that must receive this point, or refuse.
    func window(at point: CGPoint, on surface: Surface, _ pid: pid_t?) throws -> UInt32 {
        if delivery == "isolated" {
            if surface.kind == "window" { return surface.id }
            guard let hit = try windows(of: pid).first(where: { $0.rect.contains(point) }) else {
                throw Refusal("TARGET_OBSCURED")
            }
            return hit.id
        }
        let hit = receiver(point)
        if surface.kind == "window" {
            guard hit == surface.id else { throw Refusal("TARGET_OBSCURED") }
        } else {
            guard inside(point, pid) else { throw Refusal("TARGET_OBSCURED") }
        }
        return hit
    }

    /// Create an event without posting it. Refuses as stale when its window is gone.
    func mouse(_ type: CGEventType, _ point: CGPoint, _ button: CGMouseButton, window: UInt32,
               clicks: Int64 = 0, modifiers: CGEventFlags = []) throws -> CGEvent {
        guard let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point,
                                  mouseButton: button) else { throw Refusal("INPUT_UNCERTAIN") }
        event.flags = modifiers
        event.setIntegerValueField(.mouseEventClickState, value: clicks)
        guard address(event, to: window) else { throw Refusal("STALE_ELEMENT") }
        return event
    }

    /// Events posted to a process skip the system's hit test, so name the window. Fails
    /// when the host's level needs a position in a window that is gone.
    func address(_ event: CGEvent, to window: UInt32) -> Bool {
        guard delivery == "isolated" else { return true }
        event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window))
        event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent,
                                   value: Int64(window))
        return background?.locate(event, in: window) ?? true
    }

    // MARK: Background

    func reach(_ level: Any?) throws -> Bool {
        guard delivery == "isolated" else { throw Refusal("PERMISSION_DENIED") }
        switch level as? String {
        case "basic": background = nil
        case "window", "active":
            guard let found = Background(activates: level as? String == "active") else {
                throw Refusal("CAPABILITY_UNAVAILABLE")
            }
            background = found
        default: throw Refusal("INVALID_ARGUMENT")
        }
        return true
    }

    /// Whether to tell the application that it is active. In front, it already knows.
    func asleep(_ pid: pid_t?) throws -> Bool {
        guard let background, background.activates, let pid else { return false }
        let front = frontmost() == pid
        if activated { throw Refusal("PRESENTATION_VIOLATION") }
        return !front
    }

    /// Let the application believe it is active until this action ends.
    func wake(_ window: UInt32, _ pid: pid_t?, pressing: Bool) throws {
        guard let background, let pid else { return }
        func settle(_ seconds: Double) throws {
            if wait(seconds, { self.activated }) { throw Refusal("PRESENTATION_VIOLATION") }
        }
        blame = .infinity
        guard background.wake(window, of: pid) else { throw Refusal("INCONCLUSIVE") }
        try settle(0.04)
        guard pressing else { return }
        // The first press in an inactive window only activates it. Spend one far outside.
        guard let frame = bounds(of: window) else { throw Refusal("STALE_ELEMENT") }
        let outside = CGPoint(x: frame.minX - 10_000, y: frame.minY - 10_000)
        let down = try mouse(.leftMouseDown, outside, .left, window: window, clicks: 1)
        let up = try mouse(.leftMouseUp, outside, .left, window: window, clicks: 1)
        try post(down, to: pid)
        try post(up, to: pid)
        try settle(0.08)
    }

    /// Undo `wake` once the application had time to handle the action, unless the operator
    /// brought it to the front meanwhile.
    func rest(_ pid: pid_t?) -> Bool {
        guard let background, background.awake else { return true }
        _ = wait(0.1) { self.activated }
        return background.rest(telling: frontmost() != pid)
    }

    // MARK: Pointer

    /// Where the next movement starts, or nothing before the first isolated action.
    var position: CGPoint? { delivery == "shared" ? CGEvent(source: nil)?.location : place }

    /// Draw, change or remove the cursor. It appears at once, so a recording can include it.
    func present(_ value: Any?, _ pid: pid_t?) throws -> Bool {
        guard delivery != "none" else { throw Refusal("PERMISSION_DENIED") }
        guard let look = value as? Object else {
            guard value == nil || value is NSNull else { throw Refusal("INVALID_ARGUMENT") }
            cursor?.hide()
            cursor = nil
            return true
        }
        guard let color = look["color"] as? [Int], color.count == 3, let label = look["label"] as? String,
              let captured = look["captured"] as? Bool else { throw Refusal("INVALID_ARGUMENT") }
        if let cursor {
            cursor.dress(color, label, captured: captured)
            return true
        }
        let front = try windows(of: pid).first
        let drawn = Cursor()
        drawn.dress(color, label, captured: captured)
        cursor = drawn
        // Captures include only what is already on screen, so show it even before any window.
        let area = front?.rect ?? CGDisplayBounds(CGMainDisplayID())
        show(position ?? CGPoint(x: area.midX, y: area.midY))
        drawn.rise(above: front?.id ?? 0)
        return true
    }

    func show(_ point: CGPoint) {
        place = point
        cursor?.move(to: point)
    }

    /// Follow a planned path. Without `posting`, only the drawn cursor moves.
    func travel(_ path: [[Double]], over window: UInt32, _ pid: pid_t?, posting: Bool) throws {
        guard path.allSatisfy({ $0.count == 3 }) else { throw Refusal("INVALID_ARGUMENT") }
        cursor?.rise(above: window)
        let isolated = delivery == "isolated"
        func area() throws -> CGRect? { try windows(of: pid).first { $0.id == window }?.rect }
        let known = posting && isolated ? try area() : nil
        let began = uptime()
        for (index, step) in path.enumerated() {
            let due = began + step[0]
            while uptime() < due { RunLoop.main.run(until: Date().addingTimeInterval(due - uptime())) }
            if activated { throw Refusal("PRESENTATION_VIOLATION") }
            guard uptime() < deadline else { throw Refusal("INCONCLUSIVE") }
            // When late, go on from where the pointer should be by now.
            if index + 1 < path.count, uptime() >= began + path[index + 1][0] { continue }
            let point = CGPoint(x: step[1], y: step[2])
            if posting, isolated {
                // The application has no reason to see a pointer outside its window.
                guard let current = try area(), current == known else { throw Refusal("STALE_ELEMENT") }
                if current.contains(point) {
                    try post(mouse(.mouseMoved, point, .left, window: window), to: pid)
                }
            } else if posting {
                try post(mouse(.mouseMoved, point, .left, window: window), to: nil)
            }
            show(point)
        }
        tick()
        if activated { throw Refusal("PRESENTATION_VIOLATION") }
    }

    /// Bring the pointer to an action's first point, and wake the application for anything
    /// but a hover. After each of the two, leave `seconds` for the action, check the target
    /// again and move no further: either can open or move a window, and nothing was pressed
    /// in this one yet.
    func approach(_ path: [[Double]], _ action: Object, at point: CGPoint, window: UInt32, _ pid: pid_t?,
                  needing seconds: Double = 0.3, pressing button: CGMouseButton? = nil) throws {
        if path.isEmpty {
            cursor?.rise(above: window)
            show(point)
            try post(mouse(.mouseMoved, point, .left, window: window), to: delivery == "isolated" ? pid : nil)
        } else {
            try travel(path, over: window, pid, posting: true)
        }
        func check(_ seconds: Double) throws {
            guard uptime() + seconds < deadline else { throw Refusal("INCONCLUSIVE") }
            let surface = try self.surface(action["surface"], pid)
            guard try self.window(at: point, on: surface, pid) == window else { throw Refusal("TARGET_OBSCURED") }
        }
        let hover = action["kind"] as? String == "move"
        let waking = try !hover && asleep(pid)
        if !path.isEmpty || waking { try check(seconds + (waking ? 0.25 : 0)) }
        if waking {
            try wake(window, pid, pressing: button == .left)
            try check(seconds)
        }
    }

    func pointer(_ action: Object, _ kind: String, _ path: [[Double]], _ pid: pid_t?) throws {
        let surface = try self.surface(action["surface"], pid)
        guard let at = (action["at"] ?? action["from"]) as? [Double], at.count == 2 else {
            throw Refusal("INVALID_ARGUMENT")
        }
        let start = surface.point(at)
        let window = try self.window(at: start, on: surface, pid)
        let names: [String: (CGMouseButton, CGEventType, CGEventType, CGEventType)] = [
            "left": (.left, .leftMouseDown, .leftMouseDragged, .leftMouseUp),
            "right": (.right, .rightMouseDown, .rightMouseDragged, .rightMouseUp),
            "middle": (.center, .otherMouseDown, .otherMouseDragged, .otherMouseUp)]
        guard let (button, down, dragged, up) = names[action["button"] as? String ?? "left"] else {
            throw Refusal("INVALID_ARGUMENT")
        }
        let target = delivery == "isolated" ? pid : nil
        switch kind {
        case "move":
            try approach(path, action, at: start, window: window, pid)
        case "click":
            let held = flags(action["modifiers"] as? UInt32 ?? 0)
            try approach(path, action, at: start, window: window, pid, pressing: button)
            for click in 1...(action["count"] as? Int64 ?? 1) {
                // The previous click can close this window and uncover another application.
                if click > 1, (try? self.window(at: start, on: surface, pid)) != window {
                    throw Refusal("INPUT_UNCERTAIN")
                }
                // Create both first so a press can never be left without its release.
                let press, release: CGEvent
                do {
                    press = try mouse(down, start, button, window: window, clicks: click, modifiers: held)
                    release = try mouse(up, start, button, window: window, clicks: click, modifiers: held)
                } catch {
                    throw click > 1 ? Refusal("INPUT_UNCERTAIN") : error
                }
                try post(press, to: target)
                pause(0.02)
                try post(release, to: target)
                pause(0.03)
            }
        case "drag":
            guard let to = action["to"] as? [Double], to.count == 2,
                  let duration = action["duration_ms"] as? Double else { throw Refusal("INVALID_ARGUMENT") }
            let end = surface.point(to)
            _ = try self.window(at: end, on: surface, pid)
            func along(_ t: Double) -> CGPoint {
                CGPoint(x: start.x + (end.x - start.x) * t, y: start.y + (end.y - start.y) * t)
            }
            // Refuse a path that leaves the application before pressing anything.
            guard (0...32).allSatisfy({ inside(along(Double($0) / 32), pid) }) else {
                throw Refusal("TARGET_OBSCURED")
            }
            try approach(path, action, at: start, window: window, pid, needing: duration / 1000 + 0.3,
                         pressing: button)
            let press = try mouse(down, start, button, window: window, clicks: 1)
            let release = try mouse(up, end, button, window: window, clicks: 1)
            try post(press, to: target)
            let began = uptime()
            var reached = start
            var complete = false
            while !complete && uptime() < deadline {
                pause(0.016)
                let t = min(1, (uptime() - began) / max(0.05, duration / 1000))
                let next = along(t)
                guard inside(next, pid),
                      (try? post(mouse(dragged, next, button, window: window, clicks: 1), to: target)) != nil
                else { break }
                show(next)
                reached = next
                complete = t == 1
            }
            // Always release, at the last point that was still allowed.
            release.location = reached
            // Even a window that is gone by now must not leave the button pressed.
            _ = address(release, to: window)
            try post(release, to: target)
            if !complete { throw Refusal("INPUT_UNCERTAIN") }
        case "scroll":
            guard let dx = action["dx"] as? Int32, let dy = action["dy"] as? Int32 else {
                throw Refusal("INVALID_ARGUMENT")
            }
            try approach(path, action, at: start, window: window, pid)
            guard let event = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2,
                                      wheel1: -dy, wheel2: -dx, wheel3: 0) else {
                throw Refusal("INPUT_UNCERTAIN")
            }
            event.location = start
            event.flags = []
            guard address(event, to: window) else { throw Refusal("STALE_ELEMENT") }
            try post(event, to: target)
        default: throw Refusal("INVALID_ARGUMENT")
        }
    }

    /// An application reacts to shared keys as it would to the operator's, so it must be in front.
    func focused(_ pid: pid_t?) throws {
        if delivery == "shared", let pid, frontmost() != pid { throw Refusal("TARGET_NOT_FOCUSED") }
    }

    /// With application scope, keys go to that process. Posted to the desktop instead,
    /// system shortcuts such as Command-Space would reach beyond the grant.
    func stroke(_ code: CGKeyCode, _ held: CGEventFlags, _ pid: pid_t?, text: [UInt16] = []) throws {
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: false) else {
            throw Refusal("INPUT_UNCERTAIN")
        }
        for event in [down, up] {
            event.flags = held
            if !text.isEmpty { event.keyboardSetUnicodeString(stringLength: text.count, unicodeString: text) }
            try post(event, to: pid)
            pause(0.004)
        }
    }

    func type(_ text: String, _ pid: pid_t?) throws {
        var strokes: [(code: CGKeyCode, text: [UInt16])] = []
        for character in text {
            if character == "\n" || character == "\r\n" || character == "\t" {
                strokes.append((character == "\t" ? 48 : 36, []))
                continue
            }
            // One event carries a short string. Keep whole characters together.
            let units = Array(String(character).utf16)
            if let last = strokes.last, !last.text.isEmpty, last.text.count + units.count <= 20 {
                strokes[strokes.count - 1].text += units
            } else {
                strokes.append((0, units))
            }
        }
        // A stroke takes up to 25 ms. Refuse text that can't finish before typing any of it.
        guard Double(strokes.count) * 0.025 < budget else { throw Refusal("INVALID_ARGUMENT") }
        try focused(pid)
        let until = uptime() + budget
        for stroke in strokes {
            guard uptime() < until, (try? focused(pid)) != nil else { throw Refusal("INPUT_UNCERTAIN") }
            try self.stroke(stroke.code, [], pid, text: stroke.text)
        }
    }

    /// Press the control under a point without any pointer. Applications that
    /// ignore posted clicks in the background still answer accessibility.
    func press(_ action: Object, _ path: [[Double]], _ pid: pid_t?) throws {
        // The system-wide element sets the limit for every element. Zero restores it.
        let everything = AXUIElementCreateSystemWide()
        AXUIElementSetMessagingTimeout(everything, 0.5)
        defer { AXUIElementSetMessagingTimeout(everything, 0) }
        let end = uptime() + budget * 0.8
        if cursor != nil {
            let (point, window) = try target(action, pid)
            try travel(path, over: window.id, pid, posting: false)
            show(point)
        }
        // Browsers build their controls when something first asks for one.
        let until = uptime() + min(2, budget / 4)
        repeat {
            let (point, window) = try target(action, pid)
            if let owner = window.pid, let control = self.control(at: point, of: owner, until) {
                // Looking took time, and windows can move or open meanwhile.
                guard try target(action, pid).window.id == window.id else { throw Refusal("TARGET_OBSCURED") }
                // The previous action can still activate the application.
                tick()
                if activated { throw Refusal("PRESENTATION_VIOLATION") }
                let left = end - uptime()
                guard left > 0.5 else { throw Refusal("INCONCLUSIVE") }
                // An application can hold its answer while the control's menu or dialog is open.
                AXUIElementSetMessagingTimeout(control, Float(min(5, left)))
                if delivery == "isolated" { blame = .infinity }
                guard AXUIElementPerformAction(control, "AXPress" as CFString) == .success else {
                    throw Refusal("INPUT_UNCERTAIN")
                }
                return
            }
            tick()
            if activated { throw Refusal("PRESENTATION_VIOLATION") }
        } while uptime() < until
        throw Refusal("ELEMENT_NOT_FOUND")
    }

    /// The point to press and the application's front window there. An application
    /// resolves a point to its own windows, whatever else covers them.
    func target(_ action: Object, _ pid: pid_t?) throws -> (point: CGPoint, window: Surface) {
        let surface = try self.surface(action["surface"], pid)
        guard let at = action["at"] as? [Double], at.count == 2 else { throw Refusal("INVALID_ARGUMENT") }
        let exact = surface.point(at)
        // Accessibility takes single precision, so check the same rounded point.
        let point = CGPoint(x: CGFloat(Float(exact.x)), y: CGFloat(Float(exact.y)))
        guard let window = try windows(of: surface.pid ?? pid).first(where: { $0.rect.contains(point) }),
              surface.kind == "display" || window.id == surface.id else { throw Refusal("TARGET_OBSCURED") }
        return (point, window)
    }

    /// The innermost control around a point, unless it is disabled. Climb only past
    /// elements that answered, because skipping one could press what is around it.
    func control(at point: CGPoint, of owner: pid_t, _ until: Double) -> AXUIElement? {
        var hit: AXUIElement?
        guard AXUIElementCopyElementAtPosition(AXUIElementCreateApplication(owner), Float(point.x),
                                               Float(point.y), &hit) == .success else { return nil }
        let containers = ["AXApplication", "AXWindow", "AXSheet", "AXDrawer", "AXMenu", "AXMenuBar"]
        // A label or an icon can sit a few levels inside its button or link.
        for _ in 0..<8 {
            var process: pid_t = 0
            var actions: CFArray?
            guard uptime() < until, let element = hit,
                  AXUIElementGetPid(element, &process) == .success, process == owner,
                  let role = attribute(element, "AXRole") as? String, !containers.contains(role),
                  frame(element)?.contains(point) == true,
                  AXUIElementCopyActionNames(element, &actions) == .success,
                  let names = actions as? [String] else { return nil }
            if names.contains("AXPress") {
                var enabled: CFTypeRef?
                switch AXUIElementCopyAttributeValue(element, "AXEnabled" as CFString, &enabled) {
                case .success: return enabled as? Bool == true ? element : nil
                // Some controls have no such state.
                case .attributeUnsupported, .noValue: return element
                default: return nil
                }
            }
            guard let parent = attribute(element, "AXParent"), CFGetTypeID(parent) == AXUIElementGetTypeID()
            else { return nil }
            hit = (parent as! AXUIElement)
        }
        return nil
    }

    func focus(_ surface: Surface) throws {
        guard delivery == "shared", let pid = surface.pid else { throw Refusal("PERMISSION_DENIED") }
        let element = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(element, 1)
        let all = attribute(element, "AXWindows") as? [AXUIElement] ?? []
        var same = all.filter { frame($0) == surface.rect }
        // Maximized windows share a frame, so tell them apart by title.
        if same.count > 1 { same = same.filter { attribute($0, "AXTitle") as? String == surface.title } }
        guard same.count == 1 else { throw Refusal("TARGET_NOT_FOCUSED") }
        let window = same[0]
        _ = AXUIElementSetAttributeValue(window, "AXMain" as CFString, kCFBooleanTrue)
        guard AXUIElementPerformAction(window, "AXRaise" as CFString) == .success,
              AXUIElementSetAttributeValue(element, "AXFrontmost" as CFString, kCFBooleanTrue) == .success,
              wait(2, {
                  guard self.frontmost() == pid,
                        let focused = self.attribute(element, "AXFocusedWindow") else { return false }
                  return CFEqual(focused, window)
              }) else { throw Refusal("TARGET_NOT_FOCUSED") }
    }

    func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }

    func frame(_ window: AXUIElement) -> CGRect? {
        var rect = CGRect.zero
        guard let position = attribute(window, "AXPosition"), CFGetTypeID(position) == AXValueGetTypeID(),
              let size = attribute(window, "AXSize"), CFGetTypeID(size) == AXValueGetTypeID(),
              AXValueGetValue(position as! AXValue, .cgPoint, &rect.origin),
              AXValueGetValue(size as! AXValue, .cgSize, &rect.size) else { return nil }
        return rect
    }

    func input(_ message: Object, _ pid: pid_t?) throws -> Bool {
        guard delivery != "none" else { throw Refusal("PERMISSION_DENIED") }
        guard let action = message["action"] as? Object, let path = message["path"] as? [[Double]] else {
            throw Refusal("INVALID_ARGUMENT")
        }
        if activated { throw Refusal("PRESENTATION_VIOLATION") }
        deadline = uptime() + budget
        // Posting an event opens the window. A refused action leaves it alone.
        defer { if blame == .infinity { blame = uptime() + 1 } }
        let outcome = Result { try act(action, path, pid) }
        // An action that failed can leave the application awake too, and that matters more.
        let rested = rest(pid)
        if delivery == "isolated", wait(0.05, { self.activated }) { throw Refusal("PRESENTATION_VIOLATION") }
        if !rested { throw Refusal("INPUT_UNCERTAIN") }
        try outcome.get()
        return true
    }

    func act(_ action: Object, _ path: [[Double]], _ pid: pid_t?) throws {
        guard let kind = action["kind"] as? String else { throw Refusal("INVALID_ARGUMENT") }
        switch kind {
        case "key":
            guard let usage = action["usage"] as? UInt32, let code = keys[usage],
                  let bits = action["modifiers"] as? UInt32 else { throw Refusal("CAPABILITY_UNAVAILABLE") }
            try focused(pid)
            try stroke(code, flags(bits), pid)
        case "text":
            guard let text = action["text"] as? String else { throw Refusal("INVALID_ARGUMENT") }
            try type(text, pid)
        case "focus": try focus(try surface(action["surface"], pid))
        case "press": try press(action, path, pid)
        default: try pointer(action, kind, path, pid)
        }
    }

    // MARK: Pixels

    func filter(_ surface: Surface, _ pid: pid_t?) throws -> SCContentFilter {
        var content: SCShareableContent?
        var done = false
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { found, _ in
            DispatchQueue.main.async { content = found; done = true }
        }
        guard wait(5, { done }), let content else { throw Refusal("INCONCLUSIVE") }
        if surface.kind == "window" {
            guard let window = content.windows.first(where: { $0.windowID == surface.id }),
                  window.owningApplication?.processID == surface.pid else { throw Refusal("STALE_ELEMENT") }
            return SCContentFilter(desktopIndependentWindow: window)
        }
        guard let display = content.displays.first(where: { $0.displayID == surface.id }) else {
            throw Refusal("STALE_ELEMENT")
        }
        let drawn = content.windows.filter {
            $0.windowID == cursor?.id && $0.owningApplication?.processID == getpid()
        }
        let visible = cursor?.captured ?? false
        guard let pid else { return SCContentFilter(display: display, excludingWindows: visible ? [] : drawn) }
        guard let owner = content.applications.first(where: { $0.processID == pid }) else {
            throw Refusal("INCONCLUSIVE")
        }
        // A window of another application is an exception that adds it. The system would also
        // add the sound it attributes to that application, which this grant doesn't cover.
        return SCContentFilter(display: display, including: [owner],
                               exceptingWindows: visible && !sound.system ? drawn : [])
    }

    func configuration(_ surface: Surface, scale: Double) -> SCStreamConfiguration {
        let config = SCStreamConfiguration()
        // Video encoders need even dimensions.
        config.width = max(2, Int(surface.rect.width * scale) / 2 * 2)
        config.height = max(2, Int(surface.rect.height * scale) / 2 * 2)
        config.showsCursor = delivery == "shared" || binding == nil
        return config
    }

    func screenshot(_ value: Any?, _ pid: pid_t?) throws -> String {
        guard capture != "none" else { throw Refusal("PERMISSION_DENIED") }
        let surface = try self.surface(value, pid)
        var png: Data?
        var done = false
        SCScreenshotManager.captureImage(contentFilter: try filter(surface, pid),
                                         configuration: configuration(surface, scale: 1)) { image, _ in
            DispatchQueue.main.async {
                if let image { png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) }
                done = true
            }
        }
        guard wait(5, { done }), let png, png.count < 23_000_000 else { throw Refusal("CAPABILITY_UNAVAILABLE") }
        return png.base64EncodedString()
    }

    /// Continuous capture of one surface, with the granted sound. The system filters
    /// system sound by application, so an application scope also limits what is heard.
    func video(_ value: Any?, _ pid: pid_t?) throws -> (SCContentFilter, SCStreamConfiguration) {
        let surface = try self.surface(value, pid)
        let content = try filter(surface, pid)
        // H.264 encoders stop at 4096 pixels. Scale larger surfaces down to fit.
        let scale = min(Double(content.pointPixelScale), 4096 / max(surface.rect.width, surface.rect.height))
        let config = configuration(surface, scale: scale)
        config.minimumFrameInterval = CMTime(value: 1, timescale: 30)
        config.capturesAudio = sound.system
        config.sampleRate = Int(Streamer.format.sampleRate)
        config.channelCount = Int(Streamer.format.channelCount)
        config.captureMicrophone = sound.microphone
        return (content, config)
    }

    func record(_ message: Object, _ pid: pid_t?) throws -> Bool {
        guard capture == "recording" else { throw Refusal("PERMISSION_DENIED") }
        guard recorder == nil else { throw Refusal("TARGET_BUSY") }
        guard let path = message["file"] as? String, let limit = message["limit_ms"] as? Double,
              !FileManager.default.fileExists(atPath: path) else { throw Refusal("INVALID_ARGUMENT") }
        let (content, config) = try video(message["surface"], pid)
        let started = Recorder(file: URL(fileURLWithPath: path), limit: limit / 1000)
        // Keep a recording until the system confirms its end, so closing can stop it again.
        recorder = started
        do { try started.start(content, config) } catch {
            if started.settled { recorder = nil }
            throw Refusal("RECORDING_FAILED")
        }
        return true
    }

    func finishRecording() throws -> Object {
        guard let recorder else { throw Refusal("RECORDING_FAILED") }
        defer { if recorder.settled { self.recorder = nil } }
        return try recorder.clip()
    }

    func stream(_ message: Object, _ pid: pid_t?) throws -> Bool {
        guard capture == "recording" else { throw Refusal("PERMISSION_DENIED") }
        // Learn about a stream that ended while this process waited for a request.
        tick()
        guard streamer?.stopped ?? true else { throw Refusal("TARGET_BUSY") }
        guard let id = message["stream"] as? UInt32 else { throw Refusal("INVALID_ARGUMENT") }
        let (content, config) = try video(message["surface"], pid)
        try stopStream()
        let started = Streamer(id: id)
        // Keep a stream until the system confirms its end, so closing can stop it again.
        streamer = started
        do { try started.start(content, config) } catch {
            if started.stopped { streamer = nil }
            throw Refusal("STREAM_FAILED")
        }
        return true
    }

    func stopStream() throws {
        guard streamer?.stop() ?? true else { throw Refusal("STREAM_FAILED") }
        streamer = nil
    }

    // MARK: Requests

    func request(_ message: Object) throws -> Any {
        guard let op = message["op"] as? String else { throw Refusal("INVALID_ARGUMENT") }
        if op == "open" { return try open(message) }
        guard lease != nil else { throw Refusal("INVALID_ARGUMENT") }
        if op == "finish_recording" { return try finishRecording() }
        if op == "stop_stream" {
            try stopStream()
            return true
        }
        let pid = try bound()
        switch op {
        case "surfaces":
            listed = try displays() + windows(of: pid)
            return listed.map { $0.object }
        case "pointer": return try present(message["cursor"], pid)
        case "reach": return try reach(message["level"])
        case "locate": return position.map { [[$0.x, $0.y]] } ?? []
        case "input": return try input(message, pid)
        case "screenshot": return try screenshot(message["surface"], pid)
        case "record": return try record(message, pid)
        case "stream": return try stream(message, pid)
        default: throw Refusal("INVALID_ARGUMENT")
        }
    }

    func close() -> Bool {
        let recorded = recorder?.stop() ?? true
        return (streamer?.stop() ?? true) && recorded
    }
}

func reply(_ value: Object) -> Bool {
    do {
        let data = try JSONSerialization.data(withJSONObject: value)
        try FileHandle.standardOutput.write(contentsOf: data + Data([10]))
        return true
    } catch { return false }
}

signal(SIGPIPE, SIG_IGN)
umask(0o077)
Media.prepare()
// Hit testing needs a window server connection, without a Dock item or activation.
NSApplication.shared.setActivationPolicy(.prohibited)
let controller = Controller()
while true {
    controller.idle()
    guard let line = readLine(),
          let message = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? Object else { break }
    if message["op"] as? String == "close" {
        let clean = controller.close()
        _ = reply(clean ? ["ok": true] : ["error": "CLEANUP_FAILED"])
        exit(clean ? 0 : 1)
    }
    let response: Object
    do { response = ["ok": try controller.request(message)] }
    catch let error as Refusal { response = ["error": error.code] }
    catch { response = ["error": message["op"] as? String == "input" ? "INPUT_UNCERTAIN" : "INCONCLUSIVE"] }
    if !reply(response) { break }
}
exit(controller.close() ? 0 : 1)
