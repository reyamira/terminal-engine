import uniffi.terminal_engine_bindings.*

object DeviceProof {
    private fun key(variable: String): ByteArray {
        val hex = checkNotNull(System.getenv(variable)) { "Missing $variable" }
        check(hex.length == 64) { "$variable must contain 32 bytes" }
        return hex.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
    }

    private fun denied(operation: () -> Unit) {
        try {
            operation()
        } catch (_: RemoteException.Denied) {
            return
        }
        error("device reader acquired write permission")
    }

    @JvmStatic
    fun main(args: Array<String>) {
        val endpoint = deviceEndpointFromFile(checkNotNull(System.getenv("TE_DEVICE_ENDPOINT")))
        val host = checkNotNull(System.getenv("TE_DEVICE_HOST"))
        DeviceAppKey.fromBytes(key("TE_DEVICE_WRITER_KEY")).use { writerKey ->
            DeviceAppKey.fromBytes(key("TE_DEVICE_READER_KEY")).use { readerKey ->
                check(writerKey.toBytes().contentEquals(key("TE_DEVICE_WRITER_KEY")))
                check(readerKey.toBytes().contentEquals(key("TE_DEVICE_READER_KEY")))
                DeviceClient.connect(endpoint, writerKey).use { writer ->
                    DeviceClient.connect(endpoint, readerKey).use { reader ->
                        try {
                            check(writer.id() == writerKey.id() && reader.id() == readerKey.id())
                            val session = writer.sessions(host).first()
                            check(session.hostId == host)
                            val readerSession = reader.sessions(host).first { it.sessionId == session.sessionId }
                            val initial = writer.sync(session)
                            check(initial.cursor.sessionId == session.sessionId)
                            check(reader.sync(readerSession).cursor.sessionId == session.sessionId)
                            denied { reader.claim(readerSession) }
                            writer.claim(session)
                            try {
                                val text = "kotlin-device-é"
                                val bytes = "$text\n".toByteArray(Charsets.UTF_8)
                                val inputId = remoteInputId()
                                val accepted = writer.input(session, inputId, bytes)
                                try {
                                    check(accepted is RemoteInputStatus.Accepted)
                                    check(accepted.receipt.sessionId() == session.sessionId)
                                    check(accepted.receipt.end() - accepted.receipt.start() == bytes.size.toULong())
                                    val recovered = writer.receipt(session, inputId)
                                    try {
                                        check(recovered is RemoteInputStatus.Accepted)
                                        check(recovered.receipt.start() == accepted.receipt.start())
                                        check(recovered.receipt.end() == accepted.receipt.end())
                                    } finally {
                                        recovered.destroy()
                                    }
                                } finally {
                                    accepted.destroy()
                                }
                                val deadline = System.nanoTime() + 4_000_000_000L
                                var observed = writer.sync(session)
                                while (!observed.observation.text.contains(text)) {
                                    val remaining = deadline - System.nanoTime()
                                    check(remaining > 0) { "missing device PTY output" }
                                    observed = writer.watch(session, maxOf(1L, remaining / 1_000_000L).toUInt())
                                }
                                check(observed.cursor.sequence >= initial.cursor.sequence)
                                var readerObserved = reader.sync(readerSession)
                                while (!readerObserved.observation.text.contains(text)) {
                                    val remaining = deadline - System.nanoTime()
                                    check(remaining > 0) { "reader cannot sync device output" }
                                    readerObserved = reader.watch(readerSession, maxOf(1L, remaining / 1_000_000L).toUInt())
                                }
                            } finally {
                                writer.release(session)
                            }
                            denied { reader.claim(readerSession) }
                            denied {
                                reader.input(readerSession, remoteInputId(), "forbidden\n".toByteArray()).destroy()
                            }
                            denied {
                                writer.input(session, remoteInputId(), "released\n".toByteArray()).destroy()
                            }
                            println("Kotlin packaged device input/receipts/sync/watch/reader permissions: passed")
                        } finally {
                            try {
                                reader.shutdown()
                            } finally {
                                writer.shutdown()
                            }
                        }
                    }
                }
            }
        }
    }
}
