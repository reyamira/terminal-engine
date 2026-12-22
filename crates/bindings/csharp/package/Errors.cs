namespace TerminalEngine;

/// <summary>The base type for all errors that Terminal Engine reports.</summary>
public abstract class TerminalEngineException : Exception
{
    private protected TerminalEngineException(string message) : base(message) { }
}

/// <summary>
/// The native library is incompatible, rejected a malformed call, or returned invalid data.
/// The operation may have completed. Do not repeat input because of this error.
/// </summary>
public sealed class SdkException : TerminalEngineException
{
    internal SdkException(string message) : base(message) { }
}
