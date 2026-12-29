// Single-session AppKit owner. The manager's private stdin is the lifetime lease.
import AppKit
import ApplicationServices
import ScreenCaptureKit
import Darwin

typealias Object = [String: Any]
struct Refusal: Error {
    let code: String
    init(_ code: String) { self.code = code }
}

func uptime() -> Double { ProcessInfo.processInfo.systemUptime }
func tick() { RunLoop.main.run(until: Date().addingTimeInterval(0.01)) }

func attribute(_ element: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, key as CFString, &value) == .success ? value : nil
}

func canonical(_ path: String) -> URL {
    guard let absolute = realpath(path, nil) else { return URL(fileURLWithPath: path) }
    defer { free(absolute) }
    return URL(fileURLWithPath: String(cString: absolute))
}

let roles = ["textfield": "textbox", "textarea": "textbox", "radiobutton": "radio",
             "statictext": "text", "popupbutton": "combobox", "sheet": "dialog", "image": "img"]

struct Metadata: Equatable {
    let parent: Int?
    let role, native, name, identifier: String
    let enabled, secure: Bool
    let value: String?

    var object: Object {
        ["parent": parent as Any? ?? NSNull(), "role": role, "native_role": native,
         "name": name, "identifier": identifier, "enabled": enabled,
         "protected": secure, "value": value as Any? ?? NSNull()]
    }
}

struct Entry {
    let element: AXUIElement
    let metadata: Metadata
}

struct Tree {
    var entries: [Entry] = []
    var complete = true

    mutating func visit(_ node: AXUIElement, parent: Int?, depth: Int, pid: pid_t) {
        guard depth <= 48, entries.count < 4096 else { complete = false; return }
        var owner: pid_t = 0
        guard AXUIElementGetPid(node, &owner) == .success, owner == pid,
              let role = attribute(node, "AXRole") as? String else { complete = false; return }
        let subrole = attribute(node, "AXSubrole") as? String ?? ""
        let secure = subrole.contains("Secure") || role.contains("Secure")
            || attribute(node, "AXProtectedContent") as? Bool == true
        let title = secure ? "" : attribute(node, "AXTitle") as? String ?? ""
        var name = secure || !title.isEmpty ? title : attribute(node, "AXDescription") as? String ?? ""
        let native = String(role.dropFirst(role.hasPrefix("AX") ? 2 : 0)).lowercased()
        let normalized = subrole.contains("Dialog") ? "dialog" : roles[native] ?? native
        let raw = secure ? nil : attribute(node, "AXValue")
        let value = raw as? String ?? (raw as? NSNumber)?.stringValue
        if normalized == "text" && name.isEmpty { name = value ?? "" }
        let index = entries.count
        entries.append(Entry(element: node, metadata: Metadata(
            parent: parent, role: normalized, native: role, name: name,
            identifier: attribute(node, "AXIdentifier") as? String ?? "",
            enabled: attribute(node, "AXEnabled") as? Bool ?? false, secure: secure, value: value)))
        if secure { return }
        var count: CFIndex = 0
        let result = AXUIElementGetAttributeValueCount(node, "AXChildren" as CFString, &count)
        if result == .attributeUnsupported || result == .noValue { return }
        guard result == .success, count <= 4096 - entries.count else { complete = false; return }
        if count == 0 { return }
        guard let children = attribute(node, "AXChildren") as? [AXUIElement],
              children.count == count else { complete = false; return }
        for child in children {
            visit(child, parent: index, depth: depth + 1, pid: pid)
            if !complete { break }
        }
    }

    func validated(_ index: Int, against prior: Tree) throws -> Entry {
        guard complete, prior.complete, entries.indices.contains(index),
              entries.count == prior.entries.count,
              zip(entries, prior.entries).allSatisfy({ a, b in
                  CFEqual(a.element, b.element) && a.metadata == b.metadata
              }) else { throw Refusal("STALE_ELEMENT") }
        let entry = entries[index]
        guard !entry.metadata.secure else { throw Refusal("PERMISSION_DENIED") }
        return entry
    }
}

func perform(_ entry: Entry, _ action: Object) throws {
    guard entry.metadata.enabled, let kind = action["kind"] as? String else {
        throw Refusal("STALE_ELEMENT")
    }
    let node = entry.element
    let result: AXError
    if kind == "set_value" || kind == "select" {
        let key = (kind == "select" ? "AXSelected" : "AXValue") as CFString
        var settable = DarwinBoolean(false)
        guard AXUIElementIsAttributeSettable(node, key, &settable) == .success, settable.boolValue else {
            throw Refusal("CAPABILITY_UNAVAILABLE")
        }
        let value: CFTypeRef
        if kind == "select" { value = kCFBooleanTrue }
        else if let text = action["value"] as? String { value = text as CFString }
        else { throw Refusal("INVALID_ARGUMENT") }
        result = AXUIElementSetAttributeValue(node, key, value)
    } else {
        let names = ["press": "AXPress", "increment": "AXIncrement",
                     "decrement": "AXDecrement", "show_menu": "AXShowMenu"]
        var available: CFArray?
        guard let name = names[kind], AXUIElementCopyActionNames(node, &available) == .success,
              (available as? [String])?.contains(name) == true else {
            throw Refusal("CAPABILITY_UNAVAILABLE")
        }
        result = AXUIElementPerformAction(node, name as CFString)
    }
    guard result == .success else { throw Refusal("INPUT_UNCERTAIN") }
}

// ScreenCaptureKit can return covered windows but a hidden window may have no surface.
// Require a unique owner and title, and never substitute a physical display capture.
func capture(_ entry: Entry, pid: pid_t) throws -> String {
    guard entry.metadata.parent == nil,
          let title = attribute(entry.element, "AXTitle") as? String, !title.isEmpty,
          CGPreflightScreenCaptureAccess() else { throw Refusal("CAPABILITY_UNAVAILABLE") }
    var finished = false
    var png: Data?
    SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: false) { content, _ in
        let matches = content?.windows.filter { $0.owningApplication?.processID == pid && $0.title == title } ?? []
        guard matches.count == 1, let window = matches.first,
              window.frame.width > 0, window.frame.height > 0,
              window.frame.width * window.frame.height <= 16_000_000 else {
            DispatchQueue.main.async { finished = true }
            return
        }
        let config = SCStreamConfiguration()
        config.width = Int(window.frame.width)
        config.height = Int(window.frame.height)
        config.showsCursor = false
        SCScreenshotManager.captureImage(contentFilter: SCContentFilter(desktopIndependentWindow: window),
                                         configuration: config) { image, _ in
            DispatchQueue.main.async {
                if let image { png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) }
                finished = true
            }
        }
    }
    let until = uptime() + 5
    while !finished && uptime() < until { tick() }
    guard let data = png, data.count < 23_000_000 else { throw Refusal("CAPABILITY_UNAVAILABLE") }
    return data.base64EncodedString()
}

final class Owner {
    var lease: FileHandle?
    var launching = false
    var budget = 0.0
    var app: NSRunningApplication?
    var owned = false
    var target: Bundle?
    var urls: Set<URL> = []
    var hideWindows = false
    var noDock = false
    var breached = false
    var tree = Tree()
    var observers: [NSObjectProtocol] = []

    func monitor() {
        for name in [NSWorkspace.didActivateApplicationNotification, NSWorkspace.didUnhideApplicationNotification] {
            let token = NSWorkspace.shared.notificationCenter.addObserver(
                forName: name, object: nil, queue: .main
            ) { [weak self] note in
                guard let self, let other = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication,
                      let url = other.bundleURL, self.urls.contains(canonical(url.path)),
                      self.app?.processIdentifier == other.processIdentifier || self.app == nil else { return }
                if name == NSWorkspace.didActivateApplicationNotification || self.hideWindows {
                    self.breached = true
                }
            }
            observers.append(token)
        }
    }

    func open(_ message: Object) throws -> Object {
        guard lease == nil, let plan = message["plan"] as? Object,
              let leasePath = message["lease"] as? String,
              let timeout = message["timeout_ms"] as? Double, timeout > 0,
              let path = plan["path"] as? String,
              let bundle = Bundle(url: canonical(path)),
              let id = plan["application"] as? String, bundle.bundleIdentifier == id,
              let strategy = plan["strategy"] as? Object, let kind = strategy["kind"] as? String,
              let mode = plan["mode"] as? String, plan["assurance"] as? String == "monitored"
        else { throw Refusal("INVALID_ARGUMENT") }
        let fd = Darwin.open(leasePath, O_RDWR | O_CREAT | O_EXLOCK | O_NONBLOCK | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Refusal(errno == EWOULDBLOCK ? "TARGET_BUSY" : "LEASE_UNAVAILABLE") }
        lease = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        budget = timeout / 1000 * 0.85
        guard AXIsProcessTrusted() else { throw Refusal("PERMISSION_DENIED") }
        target = bundle
        hideWindows = mode == "hidden" || mode == "invisible"
        noDock = mode == "dockless" || mode == "invisible"
        urls.insert(canonical(path))
        if kind == "attach" {
            guard let pid = strategy["pid"] as? Int32, pid > 0,
                  let existing = NSRunningApplication(processIdentifier: pid),
                  matches(existing) else { throw Refusal("STALE_TARGET") }
            app = existing
            monitor()
        } else {
            var launch = bundle
            if kind == "agent_handoff" {
                guard let agent = strategy["agent"] as? String, let relay = Bundle(url: canonical(agent)),
                      relay.object(forInfoDictionaryKey: "LSUIElement") as? Bool == true,
                      relay.object(forInfoDictionaryKey: "DriverKitTargetPath") as? String == canonical(path).path,
                      relay.object(forInfoDictionaryKey: "DriverKitTargetID") as? String == id,
                      let relayID = relay.bundleIdentifier, relayID != id else {
                    throw Refusal("INVALID_ARGUMENT")
                }
                launch = relay
                urls.insert(canonical(agent))
            } else if kind != "launch_hidden" && kind != "non_activating" {
                throw Refusal("CAPABILITY_UNAVAILABLE")
            }
            guard let launchID = launch.bundleIdentifier,
                  [id, launchID].allSatisfy({ NSRunningApplication.runningApplications(withBundleIdentifier: $0).isEmpty })
            else { throw Refusal("TARGET_BUSY") }
            if noDock && dockItem() != false { throw Refusal("CAPABILITY_UNAVAILABLE") }
            monitor()
            try start(launch, hidden: kind != "non_activating")
        }
        return try checked()
    }

    func matches(_ current: NSRunningApplication) -> Bool {
        guard let target, !current.isTerminated, current.bundleIdentifier == target.bundleIdentifier,
              let url = current.bundleURL, canonical(url.path) == canonical(target.bundleURL.path),
              let file = current.executableURL, let expected = target.executableURL else { return false }
        return canonical(file.path) == canonical(expected.path)
    }

    func start(_ launch: Bundle, hidden: Bool) throws {
        let config = NSWorkspace.OpenConfiguration()
        config.activates = false
        config.hides = hidden
        config.createsNewApplicationInstance = true
        config.addsToRecentItems = false
        config.promptsUserIfNeeded = false
        let previous = Set(NSWorkspace.shared.runningApplications.map { $0.processIdentifier })
        launching = true
        let until = uptime() + budget
        NSWorkspace.shared.openApplication(at: launch.bundleURL, configuration: config) { instance, _ in
            DispatchQueue.main.async {
                defer { self.launching = false }
                guard let instance, !previous.contains(instance.processIdentifier), let url = instance.bundleURL,
                      self.urls.contains(canonical(url.path)) else { return }
                self.app = instance
                self.owned = true
            }
        }
        while launching && uptime() < until { tick() }
        guard let handle = app else { throw Refusal("LAUNCH_FAILED") }
        while !handle.isTerminated && uptime() < until {
            if let current = NSRunningApplication(processIdentifier: handle.processIdentifier), matches(current) {
                return
            }
            tick()
        }
        throw Refusal("STALE_TARGET")
    }

    func dockItem() -> Bool? {
        guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first,
              let children = attribute(AXUIElementCreateApplication(dock.processIdentifier), "AXChildren") as? [AXUIElement],
              let list = children.first(where: { attribute($0, "AXRole") as? String == "AXList" }),
              let items = attribute(list, "AXChildren") as? [AXUIElement], !items.isEmpty else { return nil }
        for item in items {
            if let url = attribute(item, "AXURL") as? URL, urls.contains(canonical(url.path)) { return true }
        }
        return false
    }

    func checked() throws -> Object {
        // Running application properties update on the main run loop.
        tick()
        guard let app, !app.isTerminated,
              let current = NSRunningApplication(processIdentifier: app.processIdentifier),
              matches(current) else { throw Refusal("TARGET_EXITED") }
        let pid = app.processIdentifier
        let active = current.isActive || NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
        let windows = hideWindows ? CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                  kCGNullWindowID) as? [Object] : nil
        let visible = windows?.contains { window in
            window[kCGWindowOwnerPID as String] as? Int32 == pid
                && (window[kCGWindowAlpha as String] as? Double ?? 1) > 0
        }
        let dock = noDock ? dockItem() : nil
        breached = breached || active || (hideWindows && visible != false)
            || (noDock && (dock != false || current.activationPolicy == .regular))
        if owned && hideWindows && visible == true { _ = current.hide() }
        if breached { throw Refusal("PRESENTATION_VIOLATION") }
        return ["pid": pid, "active": active, "visible": visible as Any? ?? NSNull(),
                "dock": dock as Any? ?? NSNull(), "breached": false]
    }

    func snapshot() throws -> Tree {
        guard let pid = app?.processIdentifier else { throw Refusal("STALE_TARGET") }
        let root = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(root, 0.5)
        guard let windows = attribute(root, "AXWindows") as? [AXUIElement] else {
            throw Refusal("INCONCLUSIVE")
        }
        var result = Tree()
        for window in windows {
            result.visit(window, parent: nil, depth: 0, pid: pid)
            if !result.complete { break }
        }
        return result
    }

    func request(_ message: Object) throws -> Any {
        if message["op"] as? String == "open" {
            return try open(message)
        }
        _ = try checked()
        guard let op = message["op"] as? String, ["observe", "act", "capture"].contains(op) else {
            throw Refusal("INVALID_ARGUMENT")
        }
        let current = try snapshot()
        if op == "observe" {
            tree = current
            return ["state": try checked(), "complete": current.complete,
                    "controls": current.entries.map { $0.metadata.object }] as Object
        }
        guard let index = message["index"] as? Int else { throw Refusal("INVALID_ARGUMENT") }
        let entry = try current.validated(index, against: tree)
        tree = Tree()
        _ = try checked()
        if message["op"] as? String == "capture", let pid = app?.processIdentifier {
            let image = try capture(entry, pid: pid)
            _ = try checked()
            return image
        }
        guard message["op"] as? String == "act", let action = message["action"] as? Object else {
            throw Refusal("INVALID_ARGUMENT")
        }
        try perform(entry, action)
        do { return try checked() } catch { throw Refusal("INPUT_UNCERTAIN") }
    }

    func close() -> Bool {
        let until = uptime() + budget
        while launching && uptime() < until { tick() }
        for observer in observers { NSWorkspace.shared.notificationCenter.removeObserver(observer) }
        if launching { return false }
        guard owned, let handle = app, !handle.isTerminated else { return true }
        guard let current = NSRunningApplication(processIdentifier: handle.processIdentifier),
              let url = current.bundleURL, urls.contains(canonical(url.path)) else { return handle.isTerminated }
        _ = handle.terminate()
        while !handle.isTerminated && uptime() < until { tick() }
        return handle.isTerminated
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
let owner = Owner()
while true {
    if owner.app != nil { _ = try? owner.checked() }
    var item = pollfd(fd: STDIN_FILENO, events: Int16(POLLIN), revents: 0)
    if poll(&item, 1, 70) <= 0 { continue }
    guard let line = readLine(), let data = line.data(using: .utf8),
          let message = try? JSONSerialization.jsonObject(with: data) as? Object else { break }
    if message["op"] as? String == "close" {
        let clean = owner.close()
        _ = reply(clean ? ["ok": true] : ["error": "CLEANUP_FAILED"])
        exit(clean ? 0 : 1)
    }
    let response: Object
    do { response = ["ok": try owner.request(message)] }
    catch let error as Refusal { response = ["error": error.code] }
    catch { response = ["error": "INCONCLUSIVE"] }
    if !reply(response) { break }
}
exit(owner.close() ? 0 : 1)
