import Foundation
import Darwin

final class Capture: @unchecked Sendable {
    private let lock = NSLock()
    private var out = Data()
    private var err = Data()
    func append(_ stdout: Data, _ stderr: Data) {
        lock.lock(); defer { lock.unlock() }
        out.append(stdout); err.append(stderr)
    }
    var streams: (Data, Data) {
        lock.lock(); defer { lock.unlock() }
        return (out, err)
    }
}

final class MountChanges: @unchecked Sendable {
    private let lock = NSLock()
    private var changes: [RuntimeMountObserver.Change] = []
    func receive(_ batch: [RuntimeMountObserver.Change]) { lock.lock(); changes += batch; lock.unlock() }
    func take() -> [RuntimeMountObserver.Change] { lock.lock(); defer { lock.unlock() }; let result = changes; changes = []; return result }
}

@main struct RuntimeProcessChecks {
    static func writeAll(_ bytes: Data, to descriptor: Int32) {
        var written = 0
        while written < bytes.count {
            let count = bytes.withUnsafeBytes { Darwin.write(descriptor, $0.baseAddress!.advanced(by: written), $0.count - written) }
            precondition(count > 0)
            written += count
        }
    }
    static func main() throws {
        let source = URL(fileURLWithPath: CommandLine.arguments[1])
        let directory = URL(fileURLWithPath: CommandLine.arguments[2])
        let native = directory.appendingPathComponent("native", isDirectory: true)
        try FileManager.default.createDirectory(at: native, withIntermediateDirectories: true)
        let mountChanges = MountChanges()
        let observer = RuntimeMountObserver(receive: mountChanges.receive)
        let observed = directory.appendingPathComponent("observed")
        try FileManager.default.createDirectory(at: observed, withIntermediateDirectories: true)
        let observedMounts = [RustRuntimeSession.Mount(source: observed, target: "/observed", readOnly: false)]
        let firstWatch = try observer.begin(observedMounts)
        let secondWatch = try observer.begin(observedMounts)
        try Data("before".utf8).write(to: observed.appendingPathComponent("file"))
        // The observer polls every 2 seconds, however long a busy host takes to run it.
        var seen = false
        let observerDeadline = Date().addingTimeInterval(30)
        while !seen && Date() < observerDeadline {
            seen = mountChanges.take().contains(.init(path: observed.path + "/file", deleted: false))
            if !seen { Thread.sleep(forTimeInterval: 0.1) }
        }
        precondition(seen)
        firstWatch.close()
        try FileManager.default.moveItem(at: observed.appendingPathComponent("file"), to: observed.appendingPathComponent("moved"))
        secondWatch.close()
        let renamed = mountChanges.take()
        precondition(renamed.contains(.init(path: observed.path + "/file", deleted: true)))
        precondition(renamed.contains(.init(path: observed.path + "/moved", deleted: false)))
        // A guest symlink is an entry, never a recursively watched host tree.
        try FileManager.default.createSymbolicLink(at: observed.appendingPathComponent("link"), withDestinationURL: native)
        let thirdWatch = try observer.begin(observedMounts)
        try Data("hidden".utf8).write(to: native.appendingPathComponent("external"))
        // Nothing should arrive, so this has to outlast a poll rather than wait for a change.
        Thread.sleep(forTimeInterval: 2.5)
        precondition(mountChanges.take().isEmpty)
        try FileManager.default.removeItem(at: observed.appendingPathComponent("link"))
        thirdWatch.close()
        try FileManager.default.removeItem(at: native.appendingPathComponent("external"))
        _ = mountChanges.take()
        let cancelledSession = try RustRuntimeSession(rootfs: source, arguments: ["/bin/sh"], environment: [])
        cancelledSession.cancel()
        try cancelledSession.refreshMounts() // Deterministic cancel-before-close window.
        try cancelledSession.close()
        let payload = Data((0..<100_000).map { UInt8(truncatingIfNeeded: $0 * 17) })
        let capture = Capture()
        let runtime = try RustRuntimeSession(
            rootfs: source,
            arguments: ["/bin/sh", "-c", "set -e; /usr/local/bin/host-cat >/tmp/copied; cat /tmp/copied; cat /root/native-file; printf after >&2; exit 7"],
            environment: ["PATH=/bin:/usr/bin"],
            storage: directory.appendingPathComponent("store"),
            nativeCommands: [.init(path: "/usr/local/bin/host-cat", handler: "trusted-cat")],
            nativeDirectory: native
        )
        let process = RustRuntimeProcess(runtime: runtime, renewableBudget: true, handler: { request, job in
            precondition(request.handler == "trusted-cat")
            return try RustRuntimeNativeIO.run(job: job) { input, output, error in
                // Fill stdout before consuming stdin: the pump must progress
                // both directions even when either socket has backpressure.
                writeAll(Data(repeating: 42, count: 100_000), to: output)
                var bytes = [UInt8](repeating: 0, count: 997)
                while true {
                    let count = Darwin.read(input, &bytes, bytes.count)
                    precondition(count >= 0)
                    if count == 0 { break }
                    writeAll(Data(bytes.prefix(count)), to: output)
                }
                writeAll(Data("native-error".utf8), to: error)
                try Data("staged".utf8).write(to: job.file("/root/native-file", write: true))
                return 0
            }
        }, output: capture.append, closeFailure: { _, error in fatalError("close failed: \(error)") })
        var sent = 0
        let deadline = Date(timeIntervalSinceNow: 30)
        while sent < payload.count {
            precondition(Date() < deadline && process.isAlive)
            sent += process.write(payload.subdata(in: sent..<payload.count))
            Thread.sleep(forTimeInterval: 0.001)
        }
        process.endInput()
        precondition(process.wait(timeout: 30) == 7)
        precondition(capture.streams.0 == Data(repeating: 42, count: 100_000) + payload + Data("staged".utf8))
        precondition(capture.streams.1 == Data("native-errorafter".utf8))
        let remaining = try FileManager.default.contentsOfDirectory(atPath: native.path)
        precondition(remaining.isEmpty)

        // Reopen through another real Swift session; no native staging path is retained.
        let reopened = try RustRuntimeSession(rootfs: source, arguments: ["/bin/cat", "/root/native-file"],
                                              environment: [], storage: directory.appendingPathComponent("store"))
        let reopenedOutput = Capture()
        let reader = RustRuntimeProcess(runtime: reopened, handler: { _, _ in 127 }, output: reopenedOutput.append,
                                        closeFailure: { _, error in fatalError("close failed: \(error)") })
        reader.endInput()
        precondition(reader.wait(timeout: 10) == 0)
        precondition(reopenedOutput.streams.0 == Data("staged".utf8))

        let waiting = try RustRuntimeSession(rootfs: source, arguments: ["/bin/sh", "-c", "/usr/local/bin/host-cat"], environment: [],
                                             nativeCommands: [.init(path: "/usr/local/bin/host-cat", handler: "waiting")])
        let started = DispatchSemaphore(value: 0)
        let stopped = DispatchSemaphore(value: 0)
        let aborted = DispatchSemaphore(value: 0)
        let cancelled = RustRuntimeProcess(runtime: waiting, handler: { _, job in
            defer { stopped.signal() }
            return try RustRuntimeNativeIO.run(job: job, abort: { aborted.signal() }) { input, _, _ in
                started.signal()
                var byte: UInt8 = 0
                _ = Darwin.read(input, &byte, 1)
                return 0
            }
        }, output: { _, _ in }, closeFailure: { _, error in fatalError("close failed: \(error)") })
        precondition(started.wait(timeout: .now() + 10) == .success)
        cancelled.cancel()
        precondition(cancelled.wait(timeout: 10) == 130)
        precondition(stopped.wait(timeout: .now() + 2) == .success)
        precondition(aborted.wait(timeout: .now() + 2) == .success)
        let assets = directory.appendingPathComponent("assets")
        try FileManager.default.createDirectory(at: assets.appendingPathComponent("etc"), withIntermediateDirectories: true)
        try Data("nameserver 127.0.0.1\n".utf8).write(to: assets.appendingPathComponent("etc/resolv.conf"))
        var configuration = RustRuntimeKernel.Configuration(source: source, legacyDatabase: URL(fileURLWithPath: CommandLine.arguments[3]),
            directory: directory.appendingPathComponent("kernel"), assets: assets)
        precondition(RustNativeRegistry.register(name: "../invalid", handler: { _, _, _, _, _ in 0 }) == -1)
        precondition(RustNativeRegistry.setAbort(name: "missing", handler: { _ in true }) == -1)
        precondition(RustNativeRegistry.register(name: "registered-cat", handler: { argc, argv, _, output, _ in
            precondition(argc == 4)
            precondition(String(cString: argv![0]!) == "registered-cat")
            precondition(String(cString: argv![1]!) == "argument")
            // FFmpeg-style option removal leaves stale tail pointers after the
            // new terminator. The registry must free only the remaining argv.
            free(argv![2]); free(argv![3]); argv![2] = nil
            let invocation = RustNativeInvocation.current!
            precondition(invocation.sessionID == "host-session" && invocation.runID == "host-run")
            precondition(invocation.fsContext == 42 && invocation.backgroundCheck)
            precondition(invocation.isLocked("/locked/../locked/file"))
            precondition(invocation.hostPath("/locked/file", writing: true) == nil)
            precondition(invocation.hostPath(directory.path, writing: false) == nil)
            let resolved = DispatchSemaphore(value: 0)
            DispatchQueue.global().async {
                precondition(RustNativeInvocation.current == nil)
                invocation.perform {
                    precondition(RustNativeInvocation.current === invocation)
                    guard let file = invocation.hostPath("/root/context-result", writing: true) else { fatalError("No scoped output") }
                    try! Data("scoped".utf8).write(to: URL(fileURLWithPath: file))
                    precondition(invocation.guestPath(file) == "/root/context-result")
                    let sibling = URL(fileURLWithPath: file).deletingLastPathComponent().appendingPathComponent("media.png").path
                    precondition(invocation.guestPath(sibling) == "/root/media.png")
                    precondition(invocation.guestPath(directory.path) == nil)
                }
                precondition(RustNativeInvocation.current == nil)
                resolved.signal()
            }
            precondition(resolved.wait(timeout: .now() + 5) == .success)
            let asyncResolved = DispatchSemaphore(value: 0)
            Task.detached {
                precondition(RustNativeInvocation.current == nil)
                await RustNativeInvocation.$taskContext.withValue(invocation) {
                    await Task.yield()
                    precondition(RustNativeInvocation.current === invocation)
                    let inherited = await Task { RustNativeInvocation.current === invocation }.value
                    precondition(inherited)
                }
                precondition(RustNativeInvocation.current == nil)
                asyncResolved.signal()
            }
            precondition(asyncResolved.wait(timeout: .now() + 5) == .success)
            writeAll(Data("owned".utf8), to: output)
            return 0
        }) == 0)
        let mediaEntered = DispatchSemaphore(value: 0)
        let mediaRelease = DispatchSemaphore(value: 0)
        let mediaAborted = DispatchSemaphore(value: 0)
        let mediaCalls = Capture()
        precondition(RustNativeRegistry.register(name: "ffmpeg", handler: { _, _, _, _, _ in
            mediaCalls.append(Data("run".utf8), Data())
            mediaEntered.signal()
            precondition(mediaRelease.wait(timeout: .now() + 10) == .success)
            return 0
        }) == 0)
        precondition(RustNativeRegistry.setAbort(name: "ffmpeg", handler: { _ in mediaAborted.signal(); return true }) == 0)
        configuration.nativeCommands = RustNativeRegistry.commands
        configuration.mountObserver = observer
        configuration.legacyMounts = ["/var/minis/attachments"]
        let kernel = RustRuntimeKernel(configuration: configuration)
        try kernel.boot()
        precondition(kernel.isBooted)
        try kernel.withFiles { files in
            precondition(try! files.stat("/var/minis/attachments", follow: false).isDirectory)
            precondition(try! files.stat("/root/unrelated-link", follow: false).mode & 0o170000 == 0o120000)
        }
        let observedProcess = try kernel.startProcess(arguments: ["/bin/sh", "-c", "echo guest > /observed/from-guest; rm /observed/moved"],
            mounts: observedMounts, handler: { _, _ in 127 }, output: { _, _ in })
        observedProcess.endInput()
        precondition(observedProcess.wait(timeout: 10) == 0)
        let guestChanges = mountChanges.take()
        precondition(guestChanges.contains(.init(path: observed.path + "/from-guest", deleted: false)))
        precondition(guestChanges.contains(.init(path: observed.path + "/moved", deleted: true)))
        try kernel.withFiles(mounts: observedMounts, writing: true) { files in
            try Data("tool".utf8).write(to: files.path("/observed/from-tool", writing: true))
        }
        precondition(mountChanges.take().contains(.init(path: observed.path + "/from-tool", deleted: false)))
        let kernelOutput = Capture()
        let locked = directory.appendingPathComponent("locked")
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        try Data("private".utf8).write(to: locked.appendingPathComponent("file"))
        let mounts = [RustRuntimeSession.Mount(source: locked, target: "/locked")]
        var owned: RustRuntimeProcess? = try kernel.startProcess(
            arguments: ["/bin/sh", "-c", "set -e; test -d /var/minis/workspace; cat /etc/resolv.conf; exec -a forged /usr/local/bin/registered-cat argument removed removed"],
            environment: ["SENKO_CHAT_SESSION_ID": "forged", "SENKO_RUN_ID": "forged"], mounts: mounts,
            handler: RustNativeRegistry.handler(scope: {
                RustNativeScope(sessionID: "host-session", runID: "host-run", fsContext: 42, backgroundCheck: true, mounts: mounts)
            }), output: kernelOutput.append)
        weak var released = owned
        owned!.endInput()
        precondition(owned!.wait(timeout: 10) == 0)
        precondition(kernelOutput.streams.0 == Data("nameserver 127.0.0.1\nowned".utf8))
        owned = nil
        let releaseDeadline = Date(timeIntervalSinceNow: 2)
        while released != nil && Date() < releaseDeadline { Thread.sleep(forTimeInterval: 0.001) }
        precondition(released == nil, "Closed process must not be retained by its owner callbacks")
        try kernel.checkpoint()
        precondition(RustNativeInvocation.current == nil)
        let scopedOutput = Capture()
        let scopedReader = try kernel.startProcess(arguments: ["/bin/cat", "/root/context-result"], handler: { _, _ in 127 }, output: scopedOutput.append)
        scopedReader.endInput()
        precondition(scopedReader.wait(timeout: 10) == 0)
        precondition(scopedOutput.streams.0 == Data("scoped".utf8))
        try kernel.withFiles(mounts: mounts, writing: true) { files in
            precondition(try! files.read("/locked/file") == Data("private".utf8))
            do { _ = try files.path("/locked/file", writing: true); fatalError("Read-only mount was writable") }
            catch { }
            precondition(try! files.stat("/root/context-result").size == 6)
            let url = try files.path("/root/context-result", writing: true)
            try Data("file-tool".utf8).write(to: url)
        }
        let afterFileTool = Capture()
        let readerAfterFileTool = try kernel.startProcess(arguments: ["/bin/cat", "/root/context-result"], handler: { _, _ in 127 }, output: afterFileTool.append)
        readerAfterFileTool.endInput()
        precondition(readerAfterFileTool.wait(timeout: 10) == 0)
        precondition(afterFileTool.streams.0 == Data("file-tool".utf8))
        try kernel.withFiles { files in
            precondition(try! files.list("/root").contains { $0.path == "/root/context-result" })
            let url = try files.path("/root/context-result", writing: true)
            try Data("discarded".utf8).write(to: url)
        }
        try kernel.withFiles { files in
            precondition(try! files.read("/root/context-result") == Data("file-tool".utf8))
        }
        // Multiple persistent chats must not evict each other's shell state.
        var chats: [(RustRuntimeProcess, Capture)] = []
        for index in 0..<8 {
            let output = Capture()
            let process = try kernel.startProcess(arguments: ["/bin/sh", "-c", "label=\(index); read value; printf '%s:%s' \"$label\" \"$value\""],
                handler: { _, _ in 127 }, output: output.append)
            chats.append((process, output))
        }
        for (process, _) in chats {
            precondition(process.write(Data("kept\n".utf8)) == 5)
            process.endInput()
        }
        for (index, chat) in chats.enumerated() {
            precondition(chat.0.wait(timeout: 10) == 0)
            precondition(chat.1.streams.0 == Data("\(index):kept".utf8))
        }
        let commands = RustCommandExecutor(kernel: kernel)
        let commandFinished = DispatchSemaphore(value: 0)
        let lineOutput = Capture()
        try commands.execute(arguments: ["/bin/sh"], input: Data("printf 'hello 中文\\n'; printf failure >&2; exit 7\n".utf8),
            scope: RustNativeScope(sessionID: nil), line: { line, error in
                if !error { lineOutput.append(Data(line.utf8), Data()) }
            }, completion: { result in
                precondition(result.exitCode == 7)
                precondition(result.output == "hello 中文\n")
                precondition(result.errorOutput == "failure")
                commandFinished.signal()
            })
        precondition(commandFinished.wait(timeout: .now() + 10) == .success)
        precondition(lineOutput.streams.0 == Data("hello 中文".utf8))
        precondition(commands.activeCount == 0)
        let cancelledCommand = DispatchSemaphore(value: 0)
        let commandID = try commands.execute(arguments: ["/bin/sh", "-c", "sleep 120"], scope: RustNativeScope(sessionID: nil), completion: { result in
            precondition(result.exitCode == 130)
            cancelledCommand.signal()
        })
        precondition(commands.cancel(commandID))
        precondition(cancelledCommand.wait(timeout: .now() + 5) == .success)
        precondition(commands.activeCount == 0)
        let mediaScope = RustNativeScope(sessionID: nil)
        let activeMedia = try kernel.startProcess(arguments: ["/bin/sh", "-c", "exec /usr/local/bin/ffmpeg"],
            handler: RustNativeRegistry.handler(scope: { mediaScope }), output: { _, _ in })
        precondition(mediaEntered.wait(timeout: .now() + 5) == .success)
        let queuedMedia = try kernel.startProcess(arguments: ["/bin/sh", "-c", "exec /usr/local/bin/ffmpeg"],
            handler: RustNativeRegistry.handler(scope: { mediaScope }), output: { _, _ in })
        Thread.sleep(forTimeInterval: 0.1)
        queuedMedia.cancel()
        precondition(queuedMedia.wait(timeout: 5) == 130)
        precondition(mediaAborted.wait(timeout: .now() + 0.1) == .timedOut)
        precondition(activeMedia.isAlive)
        mediaRelease.signal()
        precondition(activeMedia.wait(timeout: 5) == 0)
        precondition(mediaCalls.streams.0 == Data("run".utf8))
        let recoveredGlobal = directory.appendingPathComponent("recovered-global")
        try FileManager.default.createDirectory(at: recoveredGlobal, withIntermediateDirectories: true)
        try Data("canonical".utf8).write(to: recoveredGlobal.appendingPathComponent("conflict"))
        try FileManager.default.createDirectory(at: recoveredGlobal.appendingPathComponent("nested"), withIntermediateDirectories: true)
        try kernel.withFiles(writing: true) { files in
            try files.mkdir("/var/minis/skills/nested")
            try Data("nested".utf8).write(to: files.path("/var/minis/skills/nested/.hidden", writing: true))
            try Data("legacy".utf8).write(to: files.path("/var/minis/skills/conflict", writing: true))
            try Data("recovered".utf8).write(to: files.path("/var/minis/skills/only-legacy", writing: true))
        }
        let recoveryMounts = [RustRuntimeSession.Mount(source: recoveredGlobal, target: "/var/minis/skills", readOnly: false)]
        try kernel.migrateLegacyDirectories(recoveryMounts)
        try kernel.migrateLegacyDirectories(recoveryMounts)
        precondition(try! Data(contentsOf: recoveredGlobal.appendingPathComponent("conflict")) == Data("canonical".utf8))
        precondition(try! Data(contentsOf: recoveredGlobal.appendingPathComponent("only-legacy")) == Data("recovered".utf8))
        precondition(try! Data(contentsOf: recoveredGlobal.appendingPathComponent("nested/.hidden")) == Data("nested".utf8))
        try kernel.withFiles { files in
            precondition(try! files.read("/var/minis/skills/conflict") == Data("legacy".utf8))
        }
        let idle = try kernel.startProcess(arguments: ["/bin/sh", "-c", "read value"], handler: { _, _ in 127 }, output: { _, _ in })
        try kernel.quiesce()
        precondition(idle.wait(timeout: 2) == 130)
        do {
            _ = try kernel.startProcess(arguments: ["/bin/true"], handler: { _, _ in 127 }, output: { _, _ in })
            fatalError("Maintenance accepted new guest work")
        } catch { }
        do { try kernel.withFiles { _ in }; fatalError("Maintenance accepted file writes") } catch { }
        let backup = directory.appendingPathComponent("home-backup")
        try kernel.homeArchive(at: backup, restore: false)
        kernel.resumeAfterMaintenance()
        try kernel.withFiles(writing: true) { files in try Data("lost".utf8).write(to: files.path("/root/context-result", writing: true)) }
        try kernel.quiesce()
        try kernel.homeArchive(at: backup, restore: true)
        kernel.resumeAfterMaintenance()
        try kernel.withFiles { files in
            precondition(try! files.read("/root/context-result") == Data("file-tool".utf8))
        }
        print("PASS Swift owner bootstrap, descriptor streams/backpressure, native/file-tool commit, durable reopen, cancellation, maintenance/home recovery, and owner release")
    }
}
