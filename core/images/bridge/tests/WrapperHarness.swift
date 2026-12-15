import Foundation
@main struct Harness {
    static func main() throws {
        let session = try PhotoCraftSession(bytes: Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1])))
        _ = try session.apply(json: "{\"op\":\"invert\"}", expectedRevision: 1)
        let preview = try session.preview()
        precondition(preview.width == 2 && preview.height == 1 && preview.revision == 2)
        precondition(Array(preview.bytes) == [0,255,255,255,255,0,255,255])
        do {
            _ = try session.apply(json: "{\"op\":\"invert\"}", expectedRevision: 1)
            preconditionFailure("accepted stale edit")
        } catch let error as PhotoCraftSession.BridgeError { precondition(error.code == 3) }
        let saved = try session.saveNative().bytes
        try session.close()
        let reopened = try PhotoCraftSession(bytes: saved, native: true)
        let second = try reopened.preview()
        precondition(second.revision == 1)
        try reopened.exportPNG().bytes.write(to: URL(fileURLWithPath: CommandLine.arguments[2]))
        try reopened.close()
        print("Swift PASS: real pixels, stale revision, native reopen, close")
    }
}
