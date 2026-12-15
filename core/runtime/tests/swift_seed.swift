import Foundation
@main struct SeedChecks {
    static func main() {
        do {
            try RuntimeSeed.extract(URL(fileURLWithPath: CommandLine.arguments[1]), to: URL(fileURLWithPath: CommandLine.arguments[2]))
        } catch {
            fputs("\(error.localizedDescription)\n", stderr)
            exit(1)
        }
    }
}
