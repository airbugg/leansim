func swiftText() -> String {
    #if SAMPLE_FLAG
    let flag = "Swift flag is switched on"
    #else
    let flag = "Swift flag is switched off"
    #endif
    return ["Swift text, version 1", HEADER_TEXT, flag].joined(separator: "; ")
}
