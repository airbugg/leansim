import SwiftUI

@main
struct SampleApp: App {
    var body: some Scene {
        WindowGroup {
            Text([swiftText(), ObjCText.text(), String(cString: c_text())].joined(separator: "\n"))
        }
    }
}
