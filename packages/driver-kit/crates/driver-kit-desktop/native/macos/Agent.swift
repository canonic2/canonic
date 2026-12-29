// Package as an LSUIElement app with a fixed destination in its signed Info.plist.
// There is deliberately no environment, URL, IPC or argument override for the target.
import Foundation
import Darwin

// Use the filesystem spelling also used by the host. Foundation may
// shorten /private/var to /var even when the original path has no links.
func resolved(_ path: String) -> String? {
    guard let absolute = realpath(path, nil) else { return nil }
    defer { free(absolute) }
    return String(validatingCString: absolute)
}

let agent = Bundle.main
guard agent.object(forInfoDictionaryKey: "LSUIElement") as? Bool == true,
      let path = agent.object(forInfoDictionaryKey: "DriverKitTargetPath") as? String,
      path.hasPrefix("/"), path.hasSuffix(".app"),
      let identifier = agent.object(forInfoDictionaryKey: "DriverKitTargetID") as? String,
      let target = Bundle(path: path), target.bundleIdentifier == identifier,
      target.bundleIdentifier != agent.bundleIdentifier,
      let name = target.object(forInfoDictionaryKey: "CFBundleExecutable") as? String,
      !name.isEmpty, !name.contains("/"),
      let file = target.executablePath, let program = resolved(file),
      program == path + "/Contents/MacOS/" + name,
      chdir(path) == 0 else { exit(30) }

var environment = ["PATH=/usr/bin:/bin:/usr/sbin:/sbin"]
for key in ["USER", "LOGNAME", "HOME", "TMPDIR", "LANG"] {
    if let value = ProcessInfo.processInfo.environment[key] {
        environment.append(key + "=" + value)
    }
}
if agent.object(forInfoDictionaryKey: "DriverKitJavaBackground") as? Bool == true {
    environment.append("JAVA_TOOL_OPTIONS=-Dapple.awt.BackgroundOnly=true")
}
let arguments: [UnsafeMutablePointer<CChar>?] = [strdup(program), nil]
let variables: [UnsafeMutablePointer<CChar>?] = environment.map { strdup($0) } + [nil]
execve(program, arguments, variables)
exit(31)
