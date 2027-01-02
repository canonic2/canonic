// Private system calls that let background windows accept input. Used only when the
// host asks, and looked up then, so their absence breaks nothing else.
import CoreGraphics
import Darwin

func bounds(of window: UInt32) -> CGRect? {
    let info = (CGWindowListCopyWindowInfo([.optionIncludingWindow], window) as? [[String: Any]])?.first
    guard let bounds = info?[kCGWindowBounds as String] as? NSDictionary else { return nil }
    return CGRect(dictionaryRepresentation: bounds as CFDictionary)
}

final class Background {
    private typealias Place = @convention(c) (CGEvent, CGPoint) -> Void
    private typealias Process = @convention(c) (pid_t, UnsafeMutableRawPointer) -> Int32
    private typealias Record = @convention(c) (UnsafeRawPointer, UnsafeRawPointer) -> Int32

    private let place: Place
    private let activation: (process: Process, record: Record)?
    /// The process and window told that they are active, until they are told otherwise.
    private var told: (process: [UInt8], window: UInt32)?

    /// Nothing when this macOS version lacks a call that is needed.
    init?(activates: Bool) {
        let library = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY)
        func find<T>(_ name: String, in library: UnsafeMutableRawPointer?, _ type: T.Type) -> T? {
            guard let library, let address = dlsym(library, name) else { return nil }
            return unsafeBitCast(address, to: type)
        }
        guard let place = find("CGEventSetWindowLocation", in: library, Place.self) else { return nil }
        self.place = place
        guard activates else {
            activation = nil
            return
        }
        // Deprecated rather than private, but hidden from Swift. Every library is searched.
        let all = UnsafeMutableRawPointer(bitPattern: -2)
        guard let process = find("GetProcessForPID", in: all, Process.self),
              let record = find("SLPSPostEventRecordTo", in: library, Record.self) else { return nil }
        activation = (process, record)
    }

    var activates: Bool { activation != nil }
    var awake: Bool { told != nil }

    /// Say which window an event is in, and where. The window server does this for real
    /// input, and applications drop a posted press without it.
    func locate(_ event: CGEvent, in window: UInt32) -> Bool {
        guard let frame = bounds(of: window) else { return false }
        // No public name exists for this field. It holds the number of the event's window.
        event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(window))
        place(event, CGPoint(x: event.location.x - frame.minX, y: event.location.y - frame.minY))
        return true
    }

    /// Tell one process that its window became active. Nothing is raised, and the
    /// application in front hears nothing.
    func wake(_ window: UInt32, of pid: pid_t) -> Bool {
        var process = [UInt8](repeating: 0, count: 8)
        guard let activation, activation.process(pid, &process) == 0 else { return false }
        // Remember the process, because the action can close the window.
        told = (process, window)
        return tell(active: true)
    }

    /// Undo `wake`. Without `telling`, only forget it: the application really is active.
    func rest(telling: Bool) -> Bool {
        defer { told = nil }
        return !telling || tell(active: false)
    }

    private func tell(active: Bool) -> Bool {
        guard let told, let activation else { return true }
        var message = [UInt8](repeating: 0, count: 0xF8)
        message[0x04] = 0xF8
        message[0x08] = 0x0D
        message[0x8A] = active ? 1 : 2
        withUnsafeBytes(of: told.window.littleEndian) { message.replaceSubrange(0x3C..<0x40, with: $0) }
        return activation.record(told.process, message) == 0
    }
}
