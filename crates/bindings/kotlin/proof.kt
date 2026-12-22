import java.io.ByteArrayOutputStream
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import uniffi.terminal_engine_bindings.*

private fun quote(value: String): String = buildString {
    append('"')
    for (character in value) {
        when (character) {
            '"' -> append("\\\"")
            '\\' -> append("\\\\")
            '\n' -> append("\\n")
            '\r' -> append("\\r")
            '\t' -> append("\\t")
            else -> if (character < ' ') append("\\u%04x".format(character.code)) else append(character)
        }
    }
    append('"')
}

fun main() {
    val fixture = System.getenv("TERMINAL_ENGINE_CONFORMANCE_FIXTURE")
        ?: "crates/bindings/conformance/local-pty.tsv"
    val settings = mutableMapOf<String, String>()
    val vectors = mutableListOf<Triple<String, String, Int>>()
    File(fixture).readLines(Charsets.UTF_8).forEach { line ->
        val fields = line.split('\t')
        if (fields[0] == "vector") {
            check(fields.size == 4)
            vectors.add(Triple(fields[1], fields[2], fields[3].toInt()))
        } else {
            check(fields.size == 2)
            settings[fields[0]] = fields[1]
        }
    }
    check(settings["schema"] == "1" && vectors.isNotEmpty())
    val columns = settings.getValue("columns").toUInt()
    val rows = settings.getValue("rows").toUInt()
    val resizedColumns = settings.getValue("resizedColumns").toUInt()
    val resizedRows = settings.getValue("resizedRows").toUInt()
    val results = mutableListOf<String>()
    for ((identifier, text, code) in vectors) {
        val errors = mutableListOf<String>()
        try {
            Condition.fromJson("{").close()
            error("invalid condition was accepted")
        } catch (_: BindingException.InvalidCondition) {
            errors.add("invalid_condition")
        }
        val callbackEvents = ConcurrentLinkedQueue<Pair<ULong, Event>>()
        val callbackDrained = CountDownLatch(1)
        val listener = object : EventListener {
            override fun onEvent(sequence: ULong, event: Event) {
                callbackEvents.add(sequence to event)
                if (event is Event.Drained) callbackDrained.countDown()
            }
        }
        val session = Session.spawnWithOptions(
            SpawnOptions(
                program = "/bin/sh", arguments = listOf("-c", settings.getValue("script")),
                columns = columns, rows = rows, workingDirectory = "/tmp",
                environment = mapOf("BINDING_TITLE" to settings.getValue("title"),
                    "BINDING_LITERAL" to settings.getValue("literal"), "BINDING_EXIT_CODE" to code.toString()),
                inheritEnvironment = false,
            ), listener,
        )
        try {
            val ready = session.waitText("ready", 3000u).use { it.result() }
            check(ready.text.contains("value:" + settings.getValue("literal")))
            check(ready.alive && ready.columns == columns && ready.rows == rows)
            check(ready.intelligence.title?.text == settings.getValue("title"))
            check(ready.intelligence.shell?.phase == ShellPhase.PROMPT_START)
            try {
                session.send("must-not-arrive".toByteArray(), RevisionGuard(0uL, null, null)).close()
                error("stale revision admitted input")
            } catch (_: BindingException.StaleRevision) {
                errors.add("stale_revision")
            }
            session.interactiveController().use { controller ->
                check(controller.commitText("must-not-arrive").effect is InteractionEffect.Ignored)
                controller.setInputOwned(true)
                controller.focus(true)
                check(controller.key(KeyInput(
                    KeyAction.PRESS, PhysicalKey.UNIDENTIFIED, 0u, 0u, null,
                    settings.getValue("typedPrefix"), false,
                )).effect is InteractionEffect.InputSent)
            }
            session.observerView().use { observer ->
                observer.controller().use { controller ->
                    try {
                        controller.setInputOwned(true)
                        error("observer acquired input")
                    } catch (_: BindingException.Engine) {
                        // Observer authority is fixed by the native owner.
                    }
                }
                check(observer.read("viewport", "plain").contains("ready"))
            }
            session.resize(resizedColumns, resizedRows)
            session.focus(false)
            session.focus(true)
            session.paste(settings.getValue("paste").toByteArray(Charsets.UTF_8), null)
            session.send(text.toByteArray(Charsets.UTF_8), null).use { receipt ->
                session.key(KeyInput(
                    KeyAction.PRESS, PhysicalKey.ENTER, 0u, 0u, 13u, "", false,
                ), null).use { enter ->
                    check(receipt.sessionId() == ready.sessionId && enter.sessionId() == ready.sessionId)
                    val prefixBytes = (settings.getValue("typedPrefix") + settings.getValue("paste"))
                        .toByteArray(Charsets.UTF_8).size.toULong()
                    val textBytes = text.toByteArray(Charsets.UTF_8).size.toULong()
                    check(receipt.start() == prefixBytes && receipt.end() - receipt.start() == textBytes)
                    check(enter.start() == receipt.end() && enter.end() - enter.start() == 1uL)
                    val final = session.waitExit(3000u).use { it.result() }
                    val received = settings.getValue("typedPrefix") + settings.getValue("paste") + text
                    check(final.text.contains("received:$received"))
                    check(!final.alive && final.outputDrained && final.exitCode == code)
                    check(final.columns == resizedColumns && final.rows == resizedRows)
                    check(callbackDrained.await(3, TimeUnit.SECONDS)) { "callback stream did not drain" }
                    val callbacks = callbackEvents.toList()
                    check(callbacks.zipWithNext().all { (before, after) -> before.first < after.first })
                    check(callbacks.any { (_, event) -> event is Event.Exit && event.code == code })
                    val callbackOutput = ByteArrayOutputStream()
                    for ((_, event) in callbacks) {
                        if (event is Event.Output) callbackOutput.write(event.bytes)
                    }
                    check(callbackOutput.toString("UTF-8").contains("received:$received"))
                    val delivery = session.inputDelivery(receipt)
                    check(delivery.acceptedBytes == textBytes && delivery.deliveredBytes == textBytes)
                    check(delivery.state == InputDeliveryState.DELIVERED)
                    check(session.observe().text == final.text)
                    session.shutdown()
                    try {
                        session.observe()
                        error("closed session accepted observe")
                    } catch (_: BindingException.Closed) {
                        errors.add("closed")
                    }
                    results.add(listOf(
                        "\"id\":" + quote(identifier),
                        "\"received\":" + quote(received),
                        "\"exitCode\":${final.exitCode}",
                        "\"columns\":${final.columns}",
                        "\"rows\":${final.rows}",
                        "\"receiptStart\":${receipt.start()}",
                        "\"receiptBytes\":${receipt.end() - receipt.start()}",
                        "\"keyBytes\":${enter.end() - enter.start()}",
                        "\"deliveredBytes\":${delivery.deliveredBytes}",
                        "\"errors\":[${errors.joinToString(",") { quote(it) }}]",
                    ).joinToString(",", "{", "}"))
                }
            }
        } finally {
            try {
                session.shutdown()
            } finally {
                session.close()
            }
        }
    }
    println("CONFORMANCE_JSON=[${results.joinToString(",")}]")
}
