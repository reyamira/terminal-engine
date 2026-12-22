import Foundation
import TerminalEngine

@main
struct DeviceBindingProof {
    static func main() throws {
        let environment = ProcessInfo.processInfo.environment
        let endpoint = try deviceEndpointFromFile(path: environment["TE_DEVICE_ENDPOINT"]!)
        func connect(_ role: String) throws -> DeviceClient {
            let hex = environment["TE_DEVICE_\(role)_KEY"]!
            precondition(hex.count == 64)
            let bytes = stride(from: 0, to: hex.count, by: 2).map { offset -> UInt8 in
                let start = hex.index(hex.startIndex, offsetBy: offset)
                return UInt8(hex[start..<hex.index(start, offsetBy: 2)], radix: 16)!
            }
            let key = try DeviceAppKey.fromBytes(bytes: Data(bytes))
            precondition(key.toBytes() == Data(bytes))
            return try DeviceClient.connect(endpoint: endpoint, appKey: key)
        }
        let writer = try connect("WRITER")
        defer { try? writer.shutdown() }
        let reader = try connect("READER")
        defer { try? reader.shutdown() }
        let host = environment["TE_DEVICE_HOST"]!
        let sessions = try writer.sessions(hostId: host)
        precondition(!sessions.isEmpty)
        let session = sessions[0]
        precondition(session.hostId == host)
        let initial = try reader.sync(session: session)
        let readerSessions = try reader.sessions(hostId: host)
        precondition(readerSessions.contains(session))
        precondition(initial.cursor.sessionId == session.sessionId)
        try writer.claim(session: session)
        let inputId = remoteInputId()
        let input = Data("swift-device-proof\n".utf8)
        let status = try writer.input(session: session, inputId: inputId, bytes: input)
        guard case let .accepted(receipt, _) = status else {
            preconditionFailure("device input was not accepted")
        }
        precondition(receipt.sessionId() == session.sessionId)
        precondition(receipt.end() - receipt.start() == UInt64(input.count))
        guard case let .accepted(recovered, _) = try writer.receipt(session: session, inputId: inputId) else {
            preconditionFailure("device receipt lookup lost accepted input")
        }
        precondition(recovered.start() == receipt.start() && recovered.end() == receipt.end())
        let deadline = Date().addingTimeInterval(4)
        var observed = try reader.sync(session: session)
        while !observed.observation.text.contains("swift-device-proof") {
            let remaining = deadline.timeIntervalSinceNow
            precondition(remaining > 0, "missing device PTY output")
            observed = try reader.watch(session: session, timeoutMs: UInt32(max(1, remaining * 1000)))
        }
        precondition(observed.cursor.sessionId == session.sessionId)
        precondition(observed.cursor.sequence >= initial.cursor.sequence)
        try writer.release(session: session)
        do {
            try reader.claim(session: session)
            preconditionFailure("reader acquired a writer lease")
        } catch RemoteError.Denied {}
        let final = try reader.sync(session: session)
        precondition(final.observation.text.contains("swift-device-proof"))
        try writer.shutdown()
        do {
            _ = try writer.sync(session: session)
            preconditionFailure("closed device client accepted sync")
        } catch RemoteError.Closed {}
        print("Swift packaged device input/receipts/sync/watch/reader permissions/shutdown: passed")
    }
}
