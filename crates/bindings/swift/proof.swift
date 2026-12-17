import Foundation
import TerminalEngine

@main
struct BindingProof {
    static func main() throws {
        let session = try Session.spawnWithOptions(
            options: SpawnOptions(
                program: "/bin/sh",
                arguments: ["-c", "printf '\\033]0;swift-reference\\007\\033]133;A\\007value:%s\\nready\\n' \"$BINDING_LITERAL\"; read -r line; printf 'received:%s\\n' \"$line\"; exit 7"],
                columns: 80, rows: 24, workingDirectory: "/tmp",
                environment: ["BINDING_LITERAL": "$literal value"], inheritEnvironment: false
            ),
            listener: nil
        )
        defer { try? session.shutdown() }
        let ready = try session.waitText(text: "ready", timeoutMs: 3000).result()
        precondition(ready.text.contains("value:$literal value"))
        precondition(ready.alive && ready.columns == 80 && ready.rows == 24)
        precondition(ready.intelligence.title?.text == "swift-reference")
        precondition(ready.intelligence.shell?.phase == .promptStart)
        let controller = try session.interactiveController()
        if case .ignored = try controller.commitText(text: "must-not-arrive").effect {} else {
            preconditionFailure("read-only controller accepted text")
        }
        try controller.setInputOwned(owned: true)
        _ = try controller.focus(focused: true)
        if case .inputSent = try controller.key(input: KeyInput(
            action: .press, physicalKey: .unidentified, modifiers: 0,
            consumedModifiers: 0, unshiftedCodepoint: nil, text: "typed-", composing: false
        )).effect {} else {
            preconditionFailure("focused controller rejected typed input")
        }
        let observer = try session.observerView()
        do {
            try observer.controller().setInputOwned(owned: true)
            preconditionFailure("observer acquired input")
        } catch BindingError.Engine {
            // Observer authority is fixed by the native owner.
        }
        let observerText = try observer.read(scope: "viewport", format: "plain")
        precondition(observerText.contains("ready"))
        try session.resize(columns: 101, rows: 37)
        try session.focus(focused: false)
        try session.focus(focused: true)
        try session.paste(bytes: Data("hello".utf8), guard: nil)
        let receipt = try session.key(event: KeyInput(
            action: .press, physicalKey: .enter, modifiers: 0,
            consumedModifiers: 0, unshiftedCodepoint: 13, text: "", composing: false
        ), guard: nil)
        precondition(receipt.end() - receipt.start() == 1)
        let final = try session.waitExit(timeoutMs: 3000).result()
        precondition(final.text.contains("received:typed-hello"))
        precondition(!final.alive && final.outputDrained && final.exitCode == 7)
        precondition(final.columns == 101 && final.rows == 37)
        try session.shutdown()
        do {
            _ = try session.observe()
            preconditionFailure("shut down session accepted observe")
        } catch BindingError.Closed {
            // Shutdown rejects later requests without losing the final observation.
        }
        print("Swift packaged local typed input/intelligence/observer/PTY lifecycle: passed")
    }
}
