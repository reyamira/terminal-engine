using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

[assembly: DisableRuntimeMarshalling]

namespace TerminalEngine;

/// <summary>The C ABI declared in terminal-engine-interop.h.</summary>
internal static unsafe class Native
{
    private const string Library = "terminal_engine_interop";
    private const uint AbiVersion = 0x0001_0002;
    private const uint Ok = 0;
    private const uint EngineError = 1;

    // Lazy keeps the original exception. A static constructor would wrap it.
    private static readonly Lazy<bool> Compatible = new(CheckLibrary);

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeBuffer
    {
        internal byte* Data;
        internal nuint Length;

        internal readonly ReadOnlySpan<byte> Bytes => new(Data, checked((int)Length));
    }

    [DllImport(Library, ExactSpelling = true)]
    private static extern uint te_interop_abi_version();

    [DllImport(Library, ExactSpelling = true)]
    private static extern void te_interop_buffer_free(NativeBuffer buffer);

    [DllImport(Library, ExactSpelling = true)]
    private static extern uint te_sdk_schema(NativeBuffer* output);

    [DllImport(Library, ExactSpelling = true)]
    private static extern uint te_sdk_call(
        byte* method, byte* arguments, nuint length, ulong context,
        delegate* unmanaged[Cdecl]<ulong, ulong, byte*, nuint, void> listener, NativeBuffer* output);

    [DllImport(Library, ExactSpelling = true)]
    private static extern uint te_sdk_release(ulong handle);

    internal static bool Release(ulong handle) => te_sdk_release(handle) == Ok;

    internal static void Run(
        ReadOnlySpan<byte> method, WireWriter arguments,
        Func<WireReader, Exception>? readError = null, IEventListener? listener = null) =>
        Call(method, arguments, static _ => true, readError, listener);

    /// <param name="method">A UTF-8 literal. The compiler puts a NUL after its last byte.</param>
    internal static T Call<T>(
        ReadOnlySpan<byte> method, WireWriter arguments, Func<WireReader, T> read,
        Func<WireReader, Exception>? readError = null, IEventListener? listener = null)
    {
        _ = Compatible.Value;
        delegate* unmanaged[Cdecl]<ulong, ulong, byte*, nuint, void> callback = null;
        ulong context = 0;
        if (listener is not null)
        {
            // The native library owns this root from call entry, even if the call fails.
            // Only the final null event in OnEvent releases it.
            callback = &OnEvent;
            context = (ulong)GCHandle.ToIntPtr(GCHandle.Alloc(listener));
        }

        var input = arguments.Written;
        NativeBuffer output = default;
        try
        {
            uint status;
            fixed (byte* name = method)
            fixed (byte* data = input)
            {
                status = te_sdk_call(name, data, (nuint)input.Length, context, callback, &output);
            }

            var reader = new WireReader(output.Data, checked((int)output.Length));
            if (status == Ok)
            {
                var result = read(reader);
                reader.Finish();
                return result;
            }

            if (status == EngineError && readError is not null)
            {
                var error = readError(reader);
                reader.Finish();
                throw error;
            }

            throw new SdkException(
                $"{Encoding.UTF8.GetString(method)} failed (status {status}): {Encoding.UTF8.GetString(output.Bytes)}");
        }
        finally
        {
            te_interop_buffer_free(output);
        }
    }

    [UnmanagedCallersOnly(CallConvs = new[] { typeof(CallConvCdecl) })]
    private static void OnEvent(ulong context, ulong sequence, byte* data, nuint length)
    {
        try
        {
            var root = GCHandle.FromIntPtr((nint)context);
            if (data == null)
            {
                root.Free();
                return;
            }

            // The event borrows native memory. Decoding copies all strings and bytes.
            var reader = new WireReader(data, checked((int)length));
            var value = Codecs.ReadEvent(reader);
            reader.Finish();
            ((IEventListener)root.Target!).OnEvent(sequence, value);
        }
        catch (Exception failure)
        {
            Report(failure);
        }
    }

    // A managed exception must not unwind into the native owner thread.
    private static void Report(Exception failure)
    {
        try
        {
            Console.Error.WriteLine($"Terminal Engine event listener failed: {failure}");
        }
        catch (Exception)
        {
            // Standard error is unavailable, so there is no remaining place to report.
        }
    }

    private static bool CheckLibrary()
    {
        if (nint.Size != 8)
        {
            throw new PlatformNotSupportedException("Terminal Engine requires a 64-bit process.");
        }

        var version = te_interop_abi_version();
        if (version >> 16 != AbiVersion >> 16 || version < AbiVersion)
        {
            throw new SdkException($"Terminal Engine SDK requires ABI 1.2 or newer in family 1: 0x{version:x8}");
        }

        NativeBuffer output = default;
        var status = te_sdk_schema(&output);
        try
        {
            if (status != Ok)
            {
                throw new SdkException(
                    $"Cannot read the native SDK schema (status {status}): {Encoding.UTF8.GetString(output.Bytes)}");
            }

            var bytes = new Utf8JsonReader(output.Bytes);
            using var library = JsonDocument.ParseValue(ref bytes);
            using var resource = typeof(Native).Assembly.GetManifestResourceStream("TerminalEngine.schema.json")
                ?? throw new SdkException("The Terminal Engine assembly has no SDK schema.");
            using var client = JsonDocument.Parse(resource);
            CheckSchema(client.RootElement, library.RootElement);
            return true;
        }
        finally
        {
            te_interop_buffer_free(output);
        }
    }

    // A newer library can add features, types and methods. The wire format is
    // positional, so each declaration this client uses must stay identical.
    private static void CheckSchema(JsonElement client, JsonElement library)
    {
        var features = library.GetProperty("features").EnumerateArray()
            .Select(static feature => feature.GetString()).ToHashSet();
        foreach (var feature in client.GetProperty("features").EnumerateArray())
        {
            if (!features.Contains(feature.GetString()))
            {
                throw new SdkException($"The native SDK does not have the feature: {feature.GetString()}");
            }
        }

        var types = library.GetProperty("types").EnumerateObject()
            .ToDictionary(static type => type.Name, static type => type.Value);
        foreach (var type in client.GetProperty("types").EnumerateObject())
        {
            Require(types, type.Name, type.Value);
        }

        var methods = library.GetProperty("methods").EnumerateArray()
            .ToDictionary(MethodName, static method => method);
        foreach (var method in client.GetProperty("methods").EnumerateArray())
        {
            Require(methods, MethodName(method), method);
        }
    }

    private static string MethodName(JsonElement method) =>
        $"{method.GetProperty("owner").GetString()}.{method.GetProperty("name").GetString()}";

    private static void Require(Dictionary<string, JsonElement> declarations, string name, JsonElement expected)
    {
        if (!declarations.TryGetValue(name, out var actual) || !JsonElement.DeepEquals(expected, actual))
        {
            throw new SdkException($"The native SDK does not match this assembly: {name}");
        }
    }
}
