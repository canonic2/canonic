// Plays a planned mouse action or natural swipe as one event.
import Foundation
@preconcurrency import XCTest

extension TestrunRunnerTests {
    func playPointer(_ arguments: [String: Any]) throws -> ([String: Any], Data) {
        guard var plan = arguments["plan"] as? [String: Any],
            let travel = plan["travel"] as? [[Double]], let drag = plan["drag"] as? [[Double]],
            let arrival = travel.last, let end = drag.last ?? travel.last,
            (travel + drag).allSatisfy({ step in
                step.count == 3 && (0...11).contains(step[0])
                    && step[1...].allSatisfy((0...1).contains)
            })
        else {
            throw Failure(code: "INVALID_ARGUMENT", message: "A complete pointer plan is required")
        }
        // An iPhone has no mouse pointer, and XCTest would fail the whole session.
        guard plan["tool"] as? String != "mouse" || XCUIDevice.shared.supportsPointerInteraction
        else {
            throw Failure(
                code: "CAPABILITY_UNAVAILABLE", message: "This device has no mouse pointer")
        }
        let issueCount = inputIssues.count
        let app = try scope(arguments, requireForeground: true)
        let frame = app.frame
        let display = XCUIApplication(bundleIdentifier: "com.apple.springboard").frame
        func inside(_ area: CGRect, _ step: [Double]) -> [Double] {
            [
                step[0], min(max(step[1], Double(area.minX)), Double(area.maxX) - 1),
                min(max(step[2], Double(area.minY)), Double(area.maxY) - 1),
            ]
        }
        // The far edge of the display is its last point, not the one after it.
        func placed(_ step: [Double]) -> [Double] {
            inside(
                display,
                [
                    step[0], Double(display.minX) + Double(display.width) * step[1],
                    Double(display.minY) + Double(display.height) * step[2],
                ])
        }
        // What the action touches has to belong to the app, but not the way there.
        for point in [arrival, end].map(placed)
        where !frame.contains(CGPoint(x: point[1], y: point[2])) {
            throw Failure(code: "OUT_OF_SCOPE", message: "Point is outside the scoped application")
        }
        plan["travel"] = travel.map(placed)
        // A bend between two points of the app must not leave it either.
        plan["drag"] = drag.map { inside(frame, placed($0)) }
        var error: NSError?
        var refusal: Failure?
        guard let path = SBPointerPath(plan, &error) else { throw failure(error) }
        // The system's own process stays in the background while an app is in front.
        let system = (arguments["scope"] as? [String: Any])?["kind"] as? String == "system"
        // The longest plan takes about 12 seconds, and XCTest can confirm it 5 later.
        let sent = SBSynthesize(
            path, app, 20,
            { _ in
                guard system || app.state == .runningForeground, app.frame == frame else {
                    refusal = Failure(
                        code: "UI_TRANSITION", message: "Application geometry is changing")
                    return false
                }
                guard !self.stopped, Date() < self.configuration.expiresAt else {
                    refusal = Failure(
                        code: "SESSION_CLOSED", message: "Runner session ended before dispatch")
                    return false
                }
                return true
            }, &error)
        guard sent != nil else { throw refusal ?? failure(error) }
        guard inputIssues.count == issueCount else {
            throw Failure(code: "OUTCOME_UNKNOWN", message: "XCTest recorded an issue")
        }
        return (["completed": true, "observed": false], Data())
    }
    private func failure(_ error: NSError?) -> Failure {
        let code =
            error?.code == 1
            ? "CAPABILITY_UNAVAILABLE" : error?.code == 3 ? "UI_TRANSITION" : "OUTCOME_UNKNOWN"
        return Failure(
            code: code, message: error?.localizedDescription ?? "Pointer events had no reply")
    }
}
