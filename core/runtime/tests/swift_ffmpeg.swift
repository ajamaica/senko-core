import Foundation

@_silgen_name("ffmpeg_offload_register") func registerFFmpeg()

final class MediaOutput: @unchecked Sendable {
    private let lock = NSLock()
    private var bytes = Data()
    func receive(_ out: Data, _ err: Data) { lock.lock(); bytes.append(out); bytes.append(err); lock.unlock() }
    var text: String { lock.lock(); defer { lock.unlock() }; return String(decoding: bytes, as: UTF8.self) }
}
@main struct MediaChecks {
    static func main() throws {
        let source = URL(fileURLWithPath: CommandLine.arguments[1])
        let state = URL(fileURLWithPath: CommandLine.arguments[2])
        let assets = state.appendingPathComponent("assets")
        try FileManager.default.createDirectory(at: assets, withIntermediateDirectories: true)
        registerFFmpeg()
        let configuration = RustRuntimeKernel.Configuration(source: source, legacyDatabase: nil,
            directory: state, assets: assets, nativeCommands: RustNativeRegistry.commands)
        let kernel = RustRuntimeKernel(configuration: configuration)
        try kernel.boot()
        // 0.1 seconds of mono PCM. Generate input without another media library.
        var wav = Data()
        func word(_ value: UInt32, bytes: Int) { for i in 0..<bytes { wav.append(UInt8(truncatingIfNeeded: value >> (i * 8))) } }
        wav.append(Data("RIFF".utf8)); word(36 + 8820, bytes: 4); wav.append(Data("WAVEfmt ".utf8))
        word(16, bytes: 4); word(1, bytes: 2); word(1, bytes: 2); word(44100, bytes: 4)
        word(88200, bytes: 4); word(2, bytes: 2); word(16, bytes: 2); wav.append(Data("data".utf8)); word(8820, bytes: 4)
        wav.append(Data(repeating: 0, count: 8820))
        try kernel.withFiles(writing: true) { try wav.write(to: $0.path("/root/input.wav", writing: true)) }
        try kernel.withFiles(writing: true) { files in
            try files.mkdir("/root/frames")
            let pixels = Data("P6\n2 2\n255\n".utf8) + Data(repeating: 127, count: 12)
            try pixels.write(to: files.path("/root/frames/one.ppm", writing: true))
            try pixels.write(to: files.path("/root/frames/two.ppm", writing: true))
        }
        let locked = state.appendingPathComponent("locked")
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        let mounts = [RustRuntimeSession.Mount(source: locked, target: "/locked")]
        let handler = RustNativeRegistry.handler(scope: { RustNativeScope(sessionID: "media-test", mounts: mounts) })
        func run(_ command: String, expected: Int = 0) throws -> String {
            let output = MediaOutput()
            let process = try kernel.startProcess(arguments: ["/bin/sh", "-c", command], mounts: mounts, handler: handler, output: output.receive)
            process.endInput()
            let result = process.wait(timeout: 30)
            if result == nil { process.cancel() }
            precondition(result == expected, "\(command): \(String(describing: result))\n\(output.text)")
            return output.text
        }
        _ = try run("ffmpeg -nostdin -y -i /root/input.wav -c:a pcm_s16le /root/output.wav")
        _ = try run("ffmpeg -nostdin -y -pattern_type glob -framerate 1 -i '/root/frames/*.ppm' -frames:v 2 /root/sequence.gif")
        _ = try run("mkdir -p /root/segments; ffmpeg -nostdin -y -i /root/input.wav -f hls -hls_time 0.02 -hls_list_size 2 -hls_flags delete_segments /root/segments/index.m3u8")
        _ = try run("cat /root/input.wav | ffmpeg -nostdin -i pipe:0 -f wav pipe:1 > /root/pipe.wav")
        try kernel.withFiles { files in
            precondition(try! files.stat("/root/output.wav").size > 8820)
            precondition(try! files.stat("/root/pipe.wav").size > 8820)
            precondition(try! files.stat("/root/sequence.gif").size > 0)
            precondition(try! files.stat("/root/segments/index.m3u8").size > 0)
            precondition(try! files.read("/root/output.wav", maximum: 4) == Data("RIFF".utf8))
        }
        _ = try run("if ffmpeg -nostdin -y -i /root/input.wav /locked/denied.wav; then exit 9; fi")
        precondition(!FileManager.default.fileExists(atPath: locked.appendingPathComponent("denied.wav").path))
        let output = MediaOutput()
        let long = try kernel.startProcess(arguments: ["/bin/sh", "-c", "exec ffmpeg -nostdin -stream_loop -1 -re -i /root/input.wav -f null -"], mounts: mounts, handler: handler, output: output.receive)
        long.endInput()
        Thread.sleep(forTimeInterval: 1)
        precondition(long.isAlive, output.text)
        let queued = try kernel.startProcess(arguments: ["/bin/sh", "-c", "exec ffmpeg -version"], mounts: mounts, handler: handler, output: { _, _ in })
        queued.endInput()
        Thread.sleep(forTimeInterval: 0.1)
        queued.cancel()
        precondition(queued.wait(timeout: 5) == 130)
        precondition(long.isAlive, "Cancelling queued FFmpeg stopped the active worker")
        long.cancel()
        precondition(long.wait(timeout: 5) == 130)
        // Queues behind cancellation, then proves the framework can be reused.
        let version = try run("ffmpeg -version")
        precondition(version.contains("ffmpeg version"))
        _ = try run("ffmpeg -nostdin -y -i /root/input.wav -c:a pcm_s16le /root/after-cancel.wav")
        print("PASS real iOS FFmpeg: Rust files, guest pipes, image sequences, HLS, readonly mounts, queued/active cancellation and reuse")
    }
}
