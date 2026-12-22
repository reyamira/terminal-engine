using System.Runtime.InteropServices;

namespace TerminalEngine;

/// <summary>
/// A native object. Call <see cref="Dispose"/> when it is no longer necessary.
/// If another thread uses the object, the last active call releases it.
/// </summary>
public abstract class SdkObject : IDisposable
{
    private protected SdkObject(SdkHandle handle) => Handle = handle;

    internal SdkHandle Handle { get; }

    /// <summary>Release this native reference. Later calls throw <see cref="ObjectDisposedException"/>.</summary>
    public void Dispose() => Handle.Dispose();
}

/// <summary>One native reference. SafeHandle counts active calls and releases exactly once.</summary>
internal sealed class SdkHandle : SafeHandle
{
    internal SdkHandle(ulong value) : base(0, ownsHandle: true) => SetHandle(unchecked((nint)value));

    public override bool IsInvalid => handle == 0;

    /// <summary>The wire value. Read it only while a call borrows this handle.</summary>
    internal ulong Value => unchecked((ulong)DangerousGetHandle());

    protected override bool ReleaseHandle() => Native.Release(unchecked((ulong)handle));
}
