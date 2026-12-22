// Generated from the Terminal Engine SDK schema. Do not edit the generated file.
package uniffi.terminal_engine_bindings

import com.sun.jna.Callback
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import com.sun.jna.Structure
import com.sun.jna.internal.Cleaner
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

class InternalException(message: String) : Exception(message)

interface Disposable {
    fun destroy()

    companion object {
        fun destroy(vararg args: Any?) {
            for (arg in args) when (arg) {
                is Disposable -> arg.destroy()
                is Iterable<*> -> arg.forEach { destroy(it) }
                is Map<*, *> -> arg.values.forEach { destroy(it) }
            }
        }
    }
}

inline fun <T : Disposable?, R> T.use(block: (T) -> R): R = try {
    block(this)
} finally {
    this?.destroy()
}

/**
 * Receives events on the native owner thread. Do not block or call the session here.
 * Events own their data and can be retained. Raw output can contain secrets.
 * Listener exceptions go to JNA's callback exception handler, not the native owner.
 */
interface EventListener {
    fun onEvent(sequence: ULong, event: Event)
    companion object
}

// The C contract requires LP64: size_t and uint64_t both occupy eight bytes.
@Structure.FieldOrder("data", "len")
internal class SdkBuffer : Structure(), Structure.ByValue {
    @JvmField var data: Pointer? = null
    @JvmField var len: Long = 0
}

internal interface SdkEventFn : Callback {
    fun invoke(context: Long, sequence: Long, event: Pointer?, len: Long)
}

internal interface SdkLibrary : Library {
    fun te_interop_abi_version(): Int
    fun te_sdk_validate(schema: ByteArray, len: Long, error: Pointer): Int
    fun te_interop_buffer_free(buffer: SdkBuffer)
    fun te_sdk_release(handle: Long): Int
    fun te_sdk_call(
        method: String, args: ByteArray, len: Long, context: Long, listener: SdkEventFn?, out: Pointer,
    ): Int
}

private val sdk: SdkLibrary by lazy {
    val name = System.getProperty("uniffi.component.terminal_engine_bindings.libraryOverride", "terminal_engine_bindings")
    val lib = Native.load(name, SdkLibrary::class.java)
    val version = lib.te_interop_abi_version()
    if (Native.SIZE_T_SIZE != 8 || version ushr 16 != 1 || version < 0x00010002) {
        throw InternalException("Terminal Engine SDK requires LP64 and ABI 1.2 or newer in family 1: 0x${version.toUInt().toString(16)}")
    }
    val schema = expectedSdkSchema()
    val error = SdkBuffer()
    val status = lib.te_sdk_validate(schema, schema.size.toLong(), error.pointer)
    error.read()
    try {
        if (status != 0) {
            val message = Charsets.UTF_8.decode(nativeBytes(error.data, error.len))
            throw InternalException("Incompatible Terminal Engine SDK schema ($status): $message")
        }
    } finally {
        lib.te_interop_buffer_free(error)
    }
    lib
}

fun uniffiEnsureInitialized() {
    sdk
}

// Closing blocks new borrows immediately. The last active call releases the handle,
// without holding a monitor across a native call or an owner-thread callback.
internal class NativeHandle(private val value: Long) {
    private class Release(private val value: Long) : Runnable {
        override fun run() {
            val status = sdk.te_sdk_release(value)
            if (status != 0) throw InternalException("Native handle release failed: $status")
        }
    }

    private val cleanup = Cleaner.getCleaner().register(this, Release(value))
    private var active = 0
    @Volatile var closed = false
        private set

    fun close() {
        val release = synchronized(this) {
            if (closed) return
            closed = true
            active == 0
        }
        if (release) cleanup.clean()
    }

    fun <T> borrow(block: (Long) -> T): T {
        synchronized(this) {
            check(!closed) { "Native object has already been destroyed" }
            active++
        }
        try {
            return block(value)
        } finally {
            val release = synchronized(this) { --active == 0 && closed }
            if (release) cleanup.clean()
        }
    }
}

private class Arguments : ByteArrayOutputStream() {
    val data: ByteArray get() = buf

    fun writeBool(value: Boolean) = write(if (value) 1 else 0)

    fun writeShort(value: Int) {
        write(value)
        write(value ushr 8)
    }

    fun writeInt(value: Int) {
        writeShort(value)
        writeShort(value ushr 16)
    }

    fun writeLong(value: Long) {
        writeInt(value.toInt())
        writeInt((value ushr 32).toInt())
    }

    fun writeBlob(value: ByteArray) {
        writeInt(value.size)
        write(value, 0, value.size)
    }

    fun writeString(value: String) = writeBlob(value.toByteArray(Charsets.UTF_8))

    fun writeMap(value: Map<String, String>) {
        writeInt(value.size)
        for ((key, item) in value) {
            writeString(key)
            writeString(item)
        }
    }

    inline fun <T> writeList(value: List<T>, encode: (T) -> Unit) {
        writeInt(value.size)
        value.forEach(encode)
    }

    inline fun <T : Any> writeOption(value: T?, encode: (T) -> Unit) {
        writeBool(value != null)
        if (value != null) encode(value)
    }
}

private fun ByteBuffer.readMap(): Map<String, String> {
    val count = readCount()
    val values = LinkedHashMap<String, String>(count)
    repeat(count) { values[readString()] = readString() }
    return values
}

private fun nativeBytes(data: Pointer?, len: Long): ByteBuffer {
    if (len == 0L) return ByteBuffer.allocate(0)
    if (data == null || len !in 1..Int.MAX_VALUE.toLong()) throw InternalException("Invalid native buffer")
    return data.getByteBuffer(0, len).order(ByteOrder.LITTLE_ENDIAN)
}

private fun ByteBuffer.readBool(): Boolean = when (get().toInt()) {
    0 -> false
    1 -> true
    else -> throw InternalException("Invalid boolean tag")
}

private fun ByteBuffer.readCount(): Int {
    val count = int
    if (count !in 0..remaining()) throw InternalException("Invalid collection length: $count")
    return count
}

private fun ByteBuffer.readBytes(): ByteArray = ByteArray(readCount()).also { get(it) }
private fun ByteBuffer.readString(): String = String(readBytes(), Charsets.UTF_8)
private inline fun <T> ByteBuffer.readList(decode: () -> T): List<T> = List(readCount()) { decode() }
private inline fun <T> ByteBuffer.readOption(decode: () -> T): T? = if (readBool()) decode() else null

private fun ByteBuffer.readHandle(): Long = long.also {
    if (it == 0L) throw InternalException("Invalid native object handle")
}

private fun ByteBuffer.requireEnd() {
    if (hasRemaining()) throw InternalException("Unexpected trailing bytes in native response")
}

// Rust owns the context from call entry, even if session creation fails. Only
// the final null event removes the listener; it may outlive the spawning call.
private object Events : SdkEventFn {
    private val nextId = AtomicLong(1)
    private val listeners = ConcurrentHashMap<Long, EventListener>()

    fun register(listener: EventListener): Long = nextId.getAndIncrement().also { listeners[it] = listener }

    fun remove(context: Long) {
        listeners.remove(context)
    }

    override fun invoke(context: Long, sequence: Long, event: Pointer?, len: Long) {
        try {
            if (event == null && len == 0L) {
                remove(context)
                return
            }
            val bytes = nativeBytes(event, len)
            val decoded = bytes.readEvent()
            bytes.requireEnd()
            listeners.getValue(context).onEvent(sequence.toULong(), decoded)
        } catch (failure: Throwable) {
            // An application's callback or exception handler must never unwind into Rust.
            runCatching { Native.getCallbackExceptionHandler().uncaughtException(this, failure) }
        }
    }
}

private fun <T> sdkCall(
    method: String,
    listener: EventListener? = null,
    error: (ByteBuffer.() -> Exception)? = null,
    write: Arguments.() -> Unit,
    read: ByteBuffer.() -> T,
): T {
    val lib = sdk
    val args = Arguments().apply(write)
    val out = SdkBuffer()
    val context = listener?.let(Events::register) ?: 0L
    val status = try {
        lib.te_sdk_call(method, args.data, args.size().toLong(), context, if (listener == null) null else Events, out.pointer)
    } catch (failure: Throwable) {
        // JNA could not invoke the C entry point, so no final callback will follow.
        if (listener != null) Events.remove(context)
        throw failure
    }
    out.read()
    try {
        val bytes = nativeBytes(out.data, out.len)
        return when {
            status == 0 -> bytes.read().also { bytes.requireEnd() }
            status == 1 && error != null -> throw bytes.error().also { bytes.requireEnd() }
            else -> throw InternalException("$method failed ($status): ${Charsets.UTF_8.decode(bytes)}")
        }
    } finally {
        lib.te_interop_buffer_free(out)
    }
}
