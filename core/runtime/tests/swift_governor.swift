import Foundation

@main struct GovernorTests {
    static func main() throws {
        var policy = RuntimeCPUGovernor.Policy()
        policy.reset(wall: 0, cpu: 10)
        precondition(policy.duty(wall: 0.1, cpu: 10.1) == 0.5)
        precondition(policy.duty(wall: 2.1, cpu: 11) == 1)
        let yellow = policy.duty(wall: 31, cpu: 40)
        precondition(yellow >= 0.15 && yellow < 1)
        precondition(policy.duty(wall: 40, cpu: 48) == 0.03)
        precondition(policy.duty(wall: 41, cpu: 47.9999) == 0.03) // counter rounding
        precondition(policy.duty(wall: 120, cpu: 48) == 1) // suspension drains window
        precondition(policy.duty(wall: 121, cpu: 0) == 0.15) // sensor unavailable

        let governor = RuntimeCPUGovernor(readCPU: { 0 })
        governor.begin()
        let value = governor.slice(cancelled: { false }) { Thread.sleep(forTimeInterval: 0.02); return 7 }
        precondition(value == 7)
        let start = ProcessInfo.processInfo.systemUptime
        let cancelled: Int? = governor.slice(cancelled: { true }) { fatalError("cancelled guest executed") }
        precondition(cancelled == nil && ProcessInfo.processInfo.systemUptime - start < 0.05)
        let wake = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            precondition(governor.slice(cancelled: { false }) { 9 } == 9)
            wake.signal()
        }
        governor.end()
        precondition(wake.wait(timeout: .now() + 0.1) == .success)
        print("Swift background governor: policy, suspension, cancellation and foreground wake passed")
    }
}
