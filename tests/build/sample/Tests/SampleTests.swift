import XCTest
@testable import Sample

final class SampleTests: XCTestCase {
    func testSwift() {
        XCTAssertEqual(swiftText(), "Swift text, version 1; Header text, version 1; Swift flag is switched off")
    }

    func testObjectiveC() throws {
        let type = try XCTUnwrap(NSClassFromString("ObjCText") as? NSObject.Type)
        let text = type.perform(NSSelectorFromString("text"))?.takeUnretainedValue() as? String
        XCTAssertEqual(text, "Objective-C text, version 1; Header text, version 1; Objective-C flag is switched off")
    }

    func testC() throws {
        let symbol = try XCTUnwrap(dlsym(UnsafeMutableRawPointer(bitPattern: -2), "c_text"))
        let function = unsafeBitCast(symbol, to: (@convention(c) () -> UnsafePointer<CChar>).self)
        XCTAssertEqual(String(cString: function()), "C text, version 1; Header text, version 1; C flag is switched off")
    }
}
