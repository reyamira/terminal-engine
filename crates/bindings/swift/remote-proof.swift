import Foundation
import TerminalEngine

@main
struct RemoteBindingProof {
    static func main() throws {
        let environment = ProcessInfo.processInfo.environment
        func connect(_ role: String) throws -> RemoteClient {
            let hex = environment["TERMINAL_ENGINE_REMOTE_PROOF_\(role)_KEY"]!
            let bytes = stride(from: 0, to: hex.count, by: 2).map { offset -> UInt8 in
                let start = hex.index(hex.startIndex, offsetBy: offset)
                return UInt8(hex[start..<hex.index(start, offsetBy: 2)], radix: 16)!
            }
            return try RemoteClient.connect(options: RemoteOptions(
                secretKey: Data(bytes), hostId: environment["TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID"]!,
                directAddresses: environment["TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES"]!.components(separatedBy: "\n"),
                relayUrl: nil
            ))
        }
        let client = try connect("WRITER")
        defer { try? client.shutdown() }
        let observer = try connect("OBSERVER")
        defer { try? observer.shutdown() }
        let session = try client.listSessions().first!
        try client.attach(sessionId: session)
        try observer.attach(sessionId: session)
        do {
            _ = try observer.semanticSnapshot()
            preconditionFailure("observer bypassed history permission")
        } catch RemoteError.Denied {
            // The host rejects history access for this authenticated observer.
        }
        let subscription = try client.subscribeSemantic(since: nil)
        defer { subscription.cancel() }
        let initial = try subscription.next(timeoutMs: 3000)
        precondition(initial.cursor.sessionId == session && initial.timeline.enabled)
        precondition(initial.snapshot != nil && !initial.snapshot!.intelligence.replay)
        try client.claim()
        let inputId = remoteInputId()
        let status = try client.key(inputId: inputId, event: KeyInput(
            action: .press, physicalKey: .unidentified, modifiers: 0,
            consumedModifiers: 0, unshiftedCodepoint: nil, text: "swift-typed", composing: false
        ))
        guard case let .accepted(receipt, _) = status else { preconditionFailure("typed input was not accepted") }
        precondition(receipt.end() - receipt.start() == 11)
        guard case let .accepted(recovered, _) = try client.receipt(inputId: inputId) else {
            preconditionFailure("receipt lookup lost accepted input")
        }
        precondition(recovered.start() == receipt.start() && recovered.end() == receipt.end())
        _ = try client.key(inputId: remoteInputId(), event: KeyInput(
            action: .press, physicalKey: .enter, modifiers: 0,
            consumedModifiers: 0, unshiftedCodepoint: 13, text: "", composing: false
        ))
        let deadline = Date().addingTimeInterval(3)
        var observed = try client.observe()
        while !observed.observation.text.contains("reply:swift-typed") {
            let remaining = deadline.timeIntervalSinceNow
            precondition(remaining > 0, "missing remote shell output")
            observed = try client.watch(timeoutMs: UInt32(max(1, remaining * 1000)))
        }
        var update = try subscription.next(timeoutMs: 3000)
        while !(try client.semanticSnapshot().snapshot!.commands.contains(where: { $0.completionObserved })) {
            update = try subscription.next(timeoutMs: 3000)
        }
        precondition(update.cursor.revision > initial.cursor.revision)
        precondition(!update.timeline.gap)
        try client.release()
        try client.shutdown()
        do {
            _ = try client.observe()
            preconditionFailure("closed client accepted observe")
        } catch RemoteError.Closed {}
        print("Swift packaged remote typed input/receipts/semantic watch/permissions/shutdown: passed")
    }
}
