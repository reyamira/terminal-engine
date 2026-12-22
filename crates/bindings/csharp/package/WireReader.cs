using System.Buffers.Binary;
using System.Text;

namespace TerminalEngine;

/// <summary>Decode one little-endian SDK value. The caller keeps the native memory alive.</summary>
internal sealed unsafe class WireReader
{
    private readonly byte* data;
    private readonly int length;
    private int position;

    internal WireReader(byte* data, int length)
    {
        this.data = data;
        this.length = length;
    }

    internal bool Bool() => U8() switch
    {
        0 => false,
        1 => true,
        var tag => throw new SdkException($"Invalid SDK boolean: {tag}"),
    };

    internal byte U8() => Take(sizeof(byte))[0];

    internal sbyte I8() => unchecked((sbyte)U8());

    internal ushort U16() => BinaryPrimitives.ReadUInt16LittleEndian(Take(sizeof(ushort)));

    internal short I16() => BinaryPrimitives.ReadInt16LittleEndian(Take(sizeof(short)));

    internal uint U32() => BinaryPrimitives.ReadUInt32LittleEndian(Take(sizeof(uint)));

    internal int I32() => BinaryPrimitives.ReadInt32LittleEndian(Take(sizeof(int)));

    internal ulong U64() => BinaryPrimitives.ReadUInt64LittleEndian(Take(sizeof(ulong)));

    internal long I64() => BinaryPrimitives.ReadInt64LittleEndian(Take(sizeof(long)));

    internal float F32() => BinaryPrimitives.ReadSingleLittleEndian(Take(sizeof(float)));

    internal double F64() => BinaryPrimitives.ReadDoubleLittleEndian(Take(sizeof(double)));

    internal string String() => Encoding.UTF8.GetString(Take(Count()));

    internal byte[] Bytes() => Take(Count()).ToArray();

    internal IReadOnlyDictionary<string, string> Map()
    {
        var count = Count();
        var values = new Dictionary<string, string>(count);
        for (var index = 0; index < count; index++)
        {
            var key = String();
            values[key] = String();
        }

        return values;
    }

    internal IReadOnlyList<T> List<T>(Func<WireReader, T> read)
    {
        var values = new T[Count()];
        for (var index = 0; index < values.Length; index++)
        {
            values[index] = read(this);
        }

        return values;
    }

    /// <summary>Read an enum or variant tag.</summary>
    internal int Tag(string type, int count)
    {
        var tag = U32();
        return tag < (uint)count ? (int)tag : throw new SdkException($"Invalid {type} tag: {tag}");
    }

    internal SdkHandle Handle()
    {
        var value = U64();
        return value != 0 ? new SdkHandle(value) : throw new SdkException("Null SDK object handle");
    }

    internal void Finish()
    {
        if (position != length)
        {
            throw new SdkException("Unexpected bytes after an SDK value");
        }
    }

    // Each element uses at least one byte. This check also bounds allocations.
    private int Count()
    {
        var count = U32();
        return count <= (uint)(length - position)
            ? (int)count
            : throw new SdkException($"Invalid SDK length: {count}");
    }

    private ReadOnlySpan<byte> Take(int size)
    {
        if (size > length - position)
        {
            throw new SdkException("Truncated SDK value");
        }

        var bytes = new ReadOnlySpan<byte>(data + position, size);
        position += size;
        return bytes;
    }
}
