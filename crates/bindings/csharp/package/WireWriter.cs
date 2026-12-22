using System.Buffers.Binary;
using System.Text;

namespace TerminalEngine;

/// <summary>Encode call arguments. Each object stays borrowed until this writer is disposed.</summary>
internal sealed class WireWriter : IDisposable
{
    // Reject unpaired surrogates. Do not silently change terminal input or paths.
    private static readonly UTF8Encoding StrictUtf8 = new(false, throwOnInvalidBytes: true);

    private readonly List<SdkHandle> borrowed = [];
    private byte[] buffer = new byte[128];
    private int length;

    internal ReadOnlySpan<byte> Written => buffer.AsSpan(0, length);

    internal void Bool(bool value) => U8(value ? (byte)1 : (byte)0);

    internal void U8(byte value) => Reserve(sizeof(byte))[0] = value;

    internal void I8(sbyte value) => U8(unchecked((byte)value));

    internal void U16(ushort value) => BinaryPrimitives.WriteUInt16LittleEndian(Reserve(sizeof(ushort)), value);

    internal void I16(short value) => BinaryPrimitives.WriteInt16LittleEndian(Reserve(sizeof(short)), value);

    internal void U32(uint value) => BinaryPrimitives.WriteUInt32LittleEndian(Reserve(sizeof(uint)), value);

    internal void I32(int value) => BinaryPrimitives.WriteInt32LittleEndian(Reserve(sizeof(int)), value);

    internal void U64(ulong value) => BinaryPrimitives.WriteUInt64LittleEndian(Reserve(sizeof(ulong)), value);

    internal void I64(long value) => BinaryPrimitives.WriteInt64LittleEndian(Reserve(sizeof(long)), value);

    internal void F32(float value) => BinaryPrimitives.WriteSingleLittleEndian(Reserve(sizeof(float)), value);

    internal void F64(double value) => BinaryPrimitives.WriteDoubleLittleEndian(Reserve(sizeof(double)), value);

    internal void Count(int value) => U32((uint)value);

    internal void String(string value)
    {
        ArgumentNullException.ThrowIfNull(value);
        var size = StrictUtf8.GetByteCount(value);
        Count(size);
        StrictUtf8.GetBytes(value, Reserve(size));
    }

    internal void Bytes(ReadOnlySpan<byte> value)
    {
        Count(value.Length);
        value.CopyTo(Reserve(value.Length));
    }

    internal void Map(IReadOnlyDictionary<string, string> value)
    {
        Count(value.Count);
        foreach (var (key, item) in value)
        {
            String(key);
            String(item);
        }
    }

    internal void Object(SdkObject value)
    {
        ArgumentNullException.ThrowIfNull(value);
        var handle = value.Handle;
        // Reserve the list slot first, so a failed allocation cannot lose the borrow.
        borrowed.EnsureCapacity(borrowed.Count + 1);
        var added = false;
        handle.DangerousAddRef(ref added);
        borrowed.Add(handle);
        U64(handle.Value);
    }

    public void Dispose()
    {
        foreach (var handle in borrowed)
        {
            handle.DangerousRelease();
        }

        borrowed.Clear();
    }

    private Span<byte> Reserve(int size)
    {
        var end = checked(length + size);
        if (end > buffer.Length)
        {
            var doubled = Math.Min(2L * buffer.Length, Array.MaxLength);
            Array.Resize(ref buffer, (int)Math.Max(end, doubled));
        }

        var bytes = buffer.AsSpan(length, size);
        length = end;
        return bytes;
    }
}
