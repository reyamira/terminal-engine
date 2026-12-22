namespace TerminalEngine;

/// <summary>Receive ordered session events. Raw output can contain secrets.</summary>
public interface IEventListener
{
    /// <summary>
    /// Handle one event on the session's owner thread. Do not block or call the session here.
    /// Events own their data and can be retained after this method returns.
    /// The SDK writes an exception from this method to standard error and continues.
    /// The session keeps this listener alive until it shuts down.
    /// </summary>
    void OnEvent(ulong sequence, Event @event);
}
