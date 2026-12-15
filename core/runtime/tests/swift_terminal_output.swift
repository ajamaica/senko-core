import Foundation

@main struct TerminalOutputChecks {
    static func main() {
        let lock = NSLock()
        var active = true
        let cancelled = DispatchSemaphore(value: 0)
        var delivered = Data()
        let blocked = RuntimeTerminalOutput(active: { lock.withLock { active } }, receive: { delivered.append($0) })
        DispatchQueue.global().async {
            blocked.append(Data(repeating: 65, count: 2 << 20))
            cancelled.signal()
        }
        // The main queue is deliberately stalled. A bounded relay must stop its
        // producer, and cancellation must release it without a UI drain.
        precondition(cancelled.wait(timeout: .now() + 0.1) == .timedOut)
        lock.withLock { active = false }
        precondition(cancelled.wait(timeout: .now() + 1) == .success)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.03))
        precondition(delivered.isEmpty)

        let payload = Data(String(repeating: "中文\u{1b}[31m🙂\r\n", count: 100_000).utf8)
        var received = Data()
        let finished = DispatchSemaphore(value: 0)
        let relay = RuntimeTerminalOutput(active: { true }, receive: { received.append($0) })
        DispatchQueue.global().async {
            for offset in stride(from: 0, to: payload.count, by: 719) {
                relay.append(payload.subdata(in: offset..<min(payload.count, offset + 719)))
            }
            finished.signal()
        }
        let deadline = Date(timeIntervalSinceNow: 5)
        while received.count < payload.count && Date() < deadline {
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.005))
        }
        precondition(finished.wait(timeout: .now() + 1) == .success)
        precondition(received == payload, "Terminal bytes were reordered, truncated or decoded prematurely")
        print("PASS bounded terminal output, blocked-UI cancellation, ordered UTF-8/escape bytes")
    }
}
