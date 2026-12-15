import Foundation
import Darwin

// Minimal app services: the coordinator, shell adapter and Rust runtime below
// are production sources. These fixtures supply identities and app-owned paths.
final class SenkoTypeSafe {
    static let shared = SenkoTypeSafe()
    func environment(sessionId: String) async -> [String: String] { [:] }
}
final class EnvVarStore {
    static let shared = EnvVarStore()
    func allAsDict() -> [String: String] { [:] }
}
final class SenkoFsRouter {
    static let shared = SenkoFsRouter()
    private let lock = NSLock()
    private var sessions: [String] = []
    func context(for session: String) -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        if let index = sessions.firstIndex(of: session) { return UInt64(index + 1) }
        sessions.append(session); return UInt64(sessions.count)
    }
    func sid(for context: UInt64) -> String? {
        lock.lock(); defer { lock.unlock() }
        return context > 0 && context <= sessions.count ? sessions[Int(context - 1)] : nil
    }
}
final class SandboxKernel {
    static let shared = SandboxKernel()
    var kernel: RustRuntimeKernel!
    var commands: RustCommandExecutor!
    var isBooted: Bool { kernel?.isBooted == true }
    var activeCommandCount: Int { commands.activeCount }
    func execute(arguments: [String], environment: [String: String] = [:], input: Data? = nil,
                 sessionID: String? = nil, runID: String? = nil, fsContext: UInt64 = 0, backgroundCheck: Bool = false,
                 line: ((String, Bool) -> Void)? = nil, completion: @escaping (RustCommandExecutor.Result) -> Void) throws -> Int32 {
        try commands.execute(arguments: arguments, environment: environment, input: input,
            scope: RustNativeScope(sessionID: sessionID, runID: runID, fsContext: fsContext, backgroundCheck: backgroundCheck),
            line: line, completion: completion)
    }
    @discardableResult func cancel(_ id: Int32) -> Bool { commands.cancel(id) }
    func setExternalMounts(_ mounts: [RustRuntimeSession.Mount]) {}
    func mounts(sessionID: String?) throws -> [RustRuntimeSession.Mount] { [] }
    func cachedReadFile(_ path: String, sessionID: String?) throws -> URL { throw CocoaError(.fileReadUnsupportedScheme) }
}
final class Observations: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [Int32] = []
    func append(_ value: Int32) { lock.lock(); values.append(value); lock.unlock() }
    var last: Int32? { lock.lock(); defer { lock.unlock() }; return values.last }
}

@main struct CoordinatorChecks {
    static func main() async throws {
        let source = URL(fileURLWithPath: CommandLine.arguments[1])
        let directory = URL(fileURLWithPath: CommandLine.arguments[2])
        let assets = directory.appendingPathComponent("assets")
        try FileManager.default.createDirectory(at: assets.appendingPathComponent("etc"), withIntermediateDirectories: true)
        try Data("nameserver 127.0.0.1\n".utf8).write(to: assets.appendingPathComponent("etc/resolv.conf"))
        precondition(RustNativeRegistry.register(name: "identity", handler: { _, _, _, output, _ in
            let context = RustNativeInvocation.current!
            precondition(context.sessionID == "first" && context.runID == "trusted-run" && context.backgroundCheck)
            precondition(context.fsContext != 0)
            let data = Data("owner".utf8)
            precondition(data.withUnsafeBytes { Darwin.write(output, $0.baseAddress, $0.count) } == data.count)
            return 0
        }) == 0)
        let kernel = RustRuntimeKernel(configuration: .init(source: source, legacyDatabase: nil, directory: directory, assets: assets,
            nativeCommands: RustNativeRegistry.commands))
        try kernel.boot()
        SandboxKernel.shared.kernel = kernel
        SandboxKernel.shared.commands = RustCommandExecutor(kernel: kernel)
        let coordinator = ExecutionCoordinator.shared
        let ids = Observations()
        async let first = coordinator.execute(sessionId: "first", command: "sleep 0.1; printf first", timeout: 10,
            lineCallback: { _ in }, pidCallback: ids.append)
        async let second = coordinator.execute(sessionId: "second", command: "printf second", timeout: 10,
            lineCallback: { _ in }, pidCallback: { _ in })
        let both = try await (first, second)
        precondition(both.0.exitCode == 0 && both.0.output == "first")
        precondition(both.1.exitCode == 0 && both.1.output == "second")
        let identity = try await coordinator.execute(sessionId: "first",
            command: "SENKO_CHAT_SESSION_ID=forged SENKO_RUN_ID=forged /usr/local/bin/identity", timeout: 10,
            runID: "trusted-run", backgroundCheck: true, lineCallback: { _ in }, pidCallback: { _ in })
        precondition(identity.exitCode == 0 && identity.output == "owner")
        let timedOut = try await coordinator.execute(sessionId: "first", command: "sleep 120", timeout: 0.1,
            lineCallback: { _ in }, pidCallback: ids.append)
        precondition(timedOut.exitCode == 124)
        let cancelled = Task {
            try await coordinator.execute(sessionId: "first", command: "sleep 120", timeout: 10,
                lineCallback: { _ in }, pidCallback: ids.append)
        }
        try await Task.sleep(nanoseconds: 100_000_000)
        cancelled.cancel()
        let stopped = try await cancelled.value
        precondition(stopped.exitCode == 130)
        for _ in 0..<12 {
            let result = try await coordinator.execute(sessionId: "first", command: "printf restarted", timeout: 10,
                lineCallback: { _ in }, pidCallback: ids.append)
            precondition(result.exitCode == 0 && result.output == "restarted")
        }
        try await Task.sleep(nanoseconds: 50_000_000)
        precondition(ids.last == 0)
        precondition(!ExecutionCoordinator.hasRunningCommands)
        try kernel.quiesce()
        precondition(SandboxKernel.shared.activeCommandCount == 0)
        print("PASS Swift production coordinator concurrency, timeout, task cancellation, restart, and callback cleanup")
    }
}
