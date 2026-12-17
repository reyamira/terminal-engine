import Foundation
import TerminalEngine

@main
struct BindingProof {
    static func main() throws {
        let fixture = ProcessInfo.processInfo.environment["TERMINAL_ENGINE_CONFORMANCE_FIXTURE"]
            ?? "crates/bindings/conformance/local-pty.tsv"
        var settings = [String: String]()
        var vectors = [(String, String, Int32)]()
        for line in try String(contentsOfFile: fixture, encoding: .utf8).split(separator: "\n") {
            let fields = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            if fields[0] == "vector" {
                precondition(fields.count == 4)
                vectors.append((fields[1], fields[2], Int32(fields[3])!))
            } else {
                precondition(fields.count == 2)
                settings[fields[0]] = fields[1]
            }
        }
        precondition(settings["schema"] == "1" && !vectors.isEmpty)
        let columns = UInt32(settings["columns"]!)!
        let rows = UInt32(settings["rows"]!)!
        let resizedColumns = UInt32(settings["resizedColumns"]!)!
        let resizedRows = UInt32(settings["resizedRows"]!)!
        var results = [[String: Any]]()
        for (identifier, text, code) in vectors {
            var errors = [String]()
            do {
                _ = try Condition.fromJson(json: "{")
                preconditionFailure("invalid condition was accepted")
            } catch BindingError.InvalidCondition {
                errors.append("invalid_condition")
            }
            let session = try Session.spawnWithOptions(
                options: SpawnOptions(
                    program: "/bin/sh", arguments: ["-c", settings["script"]!],
                    columns: columns, rows: rows, workingDirectory: "/tmp",
                    environment: ["BINDING_TITLE": settings["title"]!,
                                  "BINDING_LITERAL": settings["literal"]!,
                                  "BINDING_EXIT_CODE": String(code)],
                    inheritEnvironment: false
                ), listener: nil
            )
            defer { try? session.shutdown() }
            let ready = try session.waitText(text: "ready", timeoutMs: 3000).result()
            precondition(ready.text.contains("value:" + settings["literal"]!))
            precondition(ready.alive && ready.columns == columns && ready.rows == rows)
            precondition(ready.intelligence.title?.text == settings["title"]!)
            precondition(ready.intelligence.shell?.phase == .promptStart)
            do {
                _ = try session.send(bytes: Data("must-not-arrive".utf8),
                                     guard: RevisionGuard(frame: 0, output: nil, signal: nil))
                preconditionFailure("stale revision admitted input")
            } catch BindingError.StaleRevision {
                errors.append("stale_revision")
            }
            let controller = try session.interactiveController()
            if case .ignored = try controller.commitText(text: "must-not-arrive").effect {} else {
                preconditionFailure("read-only controller accepted text")
            }
            try controller.setInputOwned(owned: true)
            _ = try controller.focus(focused: true)
            if case .inputSent = try controller.key(input: KeyInput(
                action: .press, physicalKey: .unidentified, modifiers: 0,
                consumedModifiers: 0, unshiftedCodepoint: nil,
                text: settings["typedPrefix"]!, composing: false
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
            try session.resize(columns: resizedColumns, rows: resizedRows)
            try session.focus(focused: false)
            try session.focus(focused: true)
            try session.paste(bytes: Data(settings["paste"]!.utf8), guard: nil)
            let receipt = try session.send(bytes: Data(text.utf8), guard: nil)
            let enter = try session.key(event: KeyInput(
                action: .press, physicalKey: .enter, modifiers: 0,
                consumedModifiers: 0, unshiftedCodepoint: 13, text: "", composing: false
            ), guard: nil)
            precondition(receipt.sessionId() == ready.sessionId && enter.sessionId() == ready.sessionId)
            precondition(receipt.start() == UInt64((settings["typedPrefix"]! + settings["paste"]!).utf8.count))
            precondition(receipt.end() - receipt.start() == UInt64(text.utf8.count))
            precondition(enter.start() == receipt.end() && enter.end() - enter.start() == 1)
            let final = try session.waitExit(timeoutMs: 3000).result()
            let received = settings["typedPrefix"]! + settings["paste"]! + text
            precondition(final.text.contains("received:" + received))
            precondition(!final.alive && final.outputDrained && final.exitCode == code)
            precondition(final.columns == resizedColumns && final.rows == resizedRows)
            let delivery = try session.inputDelivery(receipt: receipt)
            precondition(delivery.acceptedBytes == UInt64(text.utf8.count))
            precondition(delivery.deliveredBytes == UInt64(text.utf8.count) && delivery.state == .delivered)
            let retained = try session.observe()
            precondition(retained.text == final.text)
            try session.shutdown()
            do {
                _ = try session.observe()
                preconditionFailure("closed session accepted observe")
            } catch BindingError.Closed {
                errors.append("closed")
            }
            results.append([
                "id": identifier, "received": received, "exitCode": code,
                "columns": final.columns, "rows": final.rows,
                "receiptStart": receipt.start(), "receiptBytes": receipt.end() - receipt.start(),
                "keyBytes": enter.end() - enter.start(), "deliveredBytes": delivery.deliveredBytes,
                "errors": errors,
            ])
        }
        let json = try JSONSerialization.data(withJSONObject: results, options: [.sortedKeys])
        print("CONFORMANCE_JSON=" + String(decoding: json, as: UTF8.self))
    }
}
