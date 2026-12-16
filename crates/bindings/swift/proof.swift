import Foundation

@main
struct BindingProof {
    static func main() throws {
        let session = try Session.spawnWithOptions(
            options: SpawnOptions(
                program: "/bin/sh",
                arguments: ["-c", "printf 'value:%s\\nready\\n' \"$BINDING_LITERAL\"; read -r line; printf 'received:%s\\n' \"$line\"; exit 7"],
                columns: 80, rows: 24, workingDirectory: "/tmp",
                environment: ["BINDING_LITERAL": "$literal value"], inheritEnvironment: false
            ),
            listener: nil
        )
        defer { try? session.shutdown() }
        let ready = try session.waitText(text: "ready", timeoutMs: 3000).result()
        precondition(ready.text.contains("value:$literal value"))
        precondition(ready.alive && ready.columns == 80 && ready.rows == 24)
        try session.resize(columns: 101, rows: 37)
        try session.focus(focused: false)
        try session.focus(focused: true)
        try session.paste(bytes: Data("hello".utf8), guard: nil)
        let receipt = try session.send(bytes: Data([13]), guard: nil)
        precondition(receipt.end() - receipt.start() == 1)
        let final = try session.waitExit(timeoutMs: 3000).result()
        precondition(final.text.contains("received:hello"))
        precondition(!final.alive && final.outputDrained && final.exitCode == 7)
        precondition(final.columns == 101 && final.rows == 37)
        try session.shutdown()
        do {
            _ = try session.observe()
            preconditionFailure("shut down session accepted observe")
        } catch BindingError.Closed {
            // Shutdown rejects later requests without losing the final observation.
        }
        print("Swift spawn/options/paste/focus/resize/receipts/exit/shutdown: passed")
    }
}
