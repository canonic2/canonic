import AppKit

final class Button: NSButton {
    @objc func pressed() { title = "Done" }
}

let application = NSApplication.shared
let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 180, height: 70),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "Acme"
let button = Button(frame: NSRect(x: 30, y: 20, width: 120, height: 30))
button.title = "Test"
button.target = button
button.action = #selector(Button.pressed)
window.contentView?.addSubview(button)
window.orderFront(nil)
DispatchQueue.main.asyncAfter(deadline: .now() + 30) { application.terminate(nil) }
application.run()
