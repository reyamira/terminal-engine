// Generated for the Terminal Engine C SDK. Do not edit the generated file.
import Foundation
import terminal_engine_bindingsFFI

/// Transport and encoding failures, distinct from typed engine errors.
public struct TerminalEngineRuntimeError: LocalizedError, Sendable {
    public let status: UInt32?
    public let detail: String
    public var errorDescription: String? { detail }

    fileprivate init(_ detail: String, status: UInt32? = nil) {
        self.status = status
        self.detail = detail
    }
}

private protocol SDKValue {
    static func sdkRead(_ input: inout SDKReader) throws -> Self
    func sdkWrite(_ output: inout SDKWriter) throws
}

// The input borrows the native result or event only until decoding finishes.
private struct SDKReader {
    private var bytes: UnsafeRawBufferPointer

    init(_ pointer: UnsafePointer<UInt8>?, _ count: Int) {
        bytes = UnsafeRawBufferPointer(start: pointer, count: count)
    }

    mutating func complete<T>(_ decode: (inout SDKReader) throws -> T) throws -> T {
        let result = try decode(&self)
        guard bytes.isEmpty else { throw TerminalEngineRuntimeError("Trailing SDK response data") }
        return result
    }

    mutating func value<T: SDKValue>() throws -> T { try T.sdkRead(&self) }

    mutating func take(_ count: Int) throws -> UnsafeRawBufferPointer {
        guard count <= bytes.count else { throw TerminalEngineRuntimeError("Truncated SDK response") }
        let prefix = UnsafeRawBufferPointer(rebasing: bytes.prefix(count))
        bytes = UnsafeRawBufferPointer(rebasing: bytes.dropFirst(count))
        return prefix
    }

    mutating func integer<T: FixedWidthInteger>(_ type: T.Type) throws -> T {
        let raw = try take(MemoryLayout<T>.size).loadUnaligned(as: type)
        return T(littleEndian: raw)
    }

    mutating func count() throws -> Int {
        let count = Int(try integer(UInt32.self))
        // Every sequence element in the SDK occupies at least one byte.
        guard count <= bytes.count else { throw TerminalEngineRuntimeError("Invalid SDK sequence length") }
        return count
    }
}

private struct SDKWriter {
    var bytes = [UInt8]()

    mutating func append<T: SDKValue>(_ value: T) throws { try value.sdkWrite(&self) }

    mutating func integer<T: FixedWidthInteger>(_ value: T) {
        withUnsafeBytes(of: value.littleEndian) { bytes.append(contentsOf: $0) }
    }

    mutating func count(_ value: Int) throws {
        guard let count = UInt32(exactly: value) else {
            throw TerminalEngineRuntimeError("Sequence too long for the SDK")
        }
        integer(count)
    }
}

private protocol SDKInteger: FixedWidthInteger, SDKValue {}

extension SDKInteger {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        try input.integer(Self.self)
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) { output.integer(self) }
}

extension UInt8: SDKInteger {}
extension UInt16: SDKInteger {}
extension UInt32: SDKInteger {}
extension UInt64: SDKInteger {}
extension Int8: SDKInteger {}
extension Int16: SDKInteger {}
extension Int32: SDKInteger {}
extension Int64: SDKInteger {}

extension Float: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        try Self(bitPattern: input.integer(UInt32.self))
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) { output.integer(bitPattern) }
}

extension Double: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        try Self(bitPattern: input.integer(UInt64.self))
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) { output.integer(bitPattern) }
}

extension Bool: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Bool {
        switch try input.integer(UInt8.self) {
        case 0: return false
        case 1: return true
        default: throw TerminalEngineRuntimeError("Invalid SDK boolean or optional tag")
        }
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) { output.bytes.append(self ? 1 : 0) }
}

extension Optional: SDKValue where Wrapped: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        guard try Bool.sdkRead(&input) else { return nil }
        return .some(try Wrapped.sdkRead(&input))
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        (self != nil).sdkWrite(&output)
        try self?.sdkWrite(&output)
    }
}

extension String: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> String {
        let count = try input.count()
        guard let value = try String(bytes: input.take(count), encoding: .utf8) else {
            throw TerminalEngineRuntimeError("Invalid SDK UTF-8")
        }
        return value
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        try output.count(utf8.count)
        output.bytes.append(contentsOf: utf8)
    }
}

extension Data: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Data {
        let count = try input.count()
        return try Data(input.take(count))
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        try output.count(count)
        output.bytes.append(contentsOf: self)
    }
}

extension Array: SDKValue where Element: SDKValue {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        let count = try input.count()
        var values = Self()
        values.reserveCapacity(count)
        for _ in 0..<count { values.append(try input.value()) }
        return values
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        try output.count(count)
        for value in self { try value.sdkWrite(&output) }
    }
}

extension Dictionary: SDKValue where Key == String, Value == String {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        let count = try input.count()
        var values = Self(minimumCapacity: count)
        for _ in 0..<count {
            let key = try String.sdkRead(&input)
            values[key] = try String.sdkRead(&input)
        }
        return values
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        try output.count(count)
        for (key, value) in self {
            try key.sdkWrite(&output)
            try value.sdkWrite(&output)
        }
    }
}

private let sdkVersion = te_interop_abi_version()

// Swift initializes globals once, on first access. Cache failures instead of
// trapping during module initialization, and validate before retaining listeners.
private let sdkInitialization: Result<Void, TerminalEngineRuntimeError> = {
    guard te_sdk_abi_compatible(sdkVersion) != 0 else {
        return .failure(TerminalEngineRuntimeError(
            "Terminal Engine SDK requires ABI 1.2 or newer in family 1: \(sdkVersion)"))
    }
    var diagnostic = te_interop_buffer()
    defer { te_interop_buffer_free(diagnostic) }
    var expected = sdkExpectedSchema
    let status = expected.withUTF8 { bytes in
        te_sdk_validate(bytes.baseAddress, bytes.count, &diagnostic)
    }
    guard status == 0 else {
        let bytes = UnsafeBufferPointer(start: diagnostic.data, count: diagnostic.len)
        let detail = String(decoding: bytes, as: UTF8.self)
        return .failure(TerminalEngineRuntimeError(
            detail.isEmpty ? "Terminal Engine SDK schema validation failed" : detail,
            status: status))
    }
    return .success(())
}()

/// Checks ABI 1.2 and every required feature, type layout and method.
/// Compatible libraries can add methods and named types, but cannot change layouts.
/// Call this at startup to handle incompatibility before using nonthrowing methods.
public func validateNativeSDK() throws {
    try sdkInitialization.get()
}

private protocol SDKObject: AnyObject, SDKValue {
    var sdkHandle: UInt64 { get }
    init(unsafeFromHandle handle: UInt64)
}

extension SDKObject {
    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {
        let handle = try input.integer(UInt64.self)
        guard handle != 0 else { throw TerminalEngineRuntimeError("Null SDK object handle") }
        return Self(unsafeFromHandle: handle)
    }

    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {
        guard sdkHandle != 0 else { throw TerminalEngineRuntimeError("Object has no native handle") }
        output.integer(sdkHandle)
    }

    fileprivate func releaseHandle() {
        if sdkHandle != 0, (try? validateNativeSDK()) != nil {
            _ = te_sdk_release(sdkHandle)
        }
    }
}

/// Receives events on the native owner thread. Do not block or call the session here.
/// Events own their data and can be retained. Raw output can contain secrets.
public protocol EventListener: AnyObject, Sendable {
    func onEvent(sequence: UInt64, event: Event)
}

private final class ListenerContext {
    let listener: EventListener
    init(_ listener: EventListener) { self.listener = listener }
}

private let receiveEvent: te_sdk_event_fn = { context, sequence, bytes, count in
    guard let pointer = UnsafeRawPointer(bitPattern: UInt(context)) else { return }
    let owner = Unmanaged<ListenerContext>.fromOpaque(pointer)
    guard let bytes else {
        owner.release()
        return
    }
    var input = SDKReader(bytes, count)
    guard let event = try? input.complete(Event.sdkRead) else { return }
    owner.takeUnretainedValue().listener.onEvent(sequence: sequence, event: event)
}

private func sdkCall<Result, Owners>(
    _ method: String,
    keeping owners: Owners,
    listener: EventListener? = nil,
    failure: ((inout SDKReader) throws -> Swift.Error)? = nil,
    read: (inout SDKReader) throws -> Result,
    write: (inout SDKWriter) throws -> Void = { _ in }
) throws -> Result {
    try validateNativeSDK()
    var request = SDKWriter()
    try write(&request)
    var result = te_interop_buffer()
    // The native call consumes this retain even when the operation fails.
    let context = listener.map {
        UInt64(UInt(bitPattern: Unmanaged.passRetained(ListenerContext($0)).toOpaque()))
    } ?? 0
    let status = withExtendedLifetime(owners) {
        request.bytes.withUnsafeBufferPointer { buffer in
            te_sdk_call(method, buffer.baseAddress, buffer.count, context,
                        context == 0 ? nil : receiveEvent, &result)
        }
    }
    defer { te_interop_buffer_free(result) }
    var input = SDKReader(result.data, result.len)
    if status == 0 { return try input.complete(read) }
    if status == 1, let failure {
        let error = try input.complete(failure)
        throw error
    }
    let bytes = UnsafeBufferPointer(start: result.data, count: result.len)
    throw TerminalEngineRuntimeError(String(decoding: bytes, as: UTF8.self), status: status)
}
