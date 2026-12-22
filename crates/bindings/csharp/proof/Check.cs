using System.Diagnostics;
using System.Runtime.CompilerServices;
using TerminalEngine;

internal static class Check
{
    internal const uint TimeoutMs = 5000;

    internal static void That(bool condition, [CallerArgumentExpression(nameof(condition))] string? message = null)
    {
        if (!condition)
        {
            throw new InvalidOperationException($"Check failed: {message}");
        }
    }

    internal static T Throws<T>(Action operation, [CallerArgumentExpression(nameof(operation))] string? message = null)
        where T : Exception
    {
        try
        {
            operation();
        }
        catch (T expected)
        {
            return expected;
        }

        throw new InvalidOperationException($"Expected {typeof(T)}: {message}");
    }

    internal static KeyInput Key(PhysicalKey physical, string text = "", uint? codepoint = null) => new()
    {
        Action = KeyAction.Press,
        PhysicalKey = physical,
        Modifiers = 0,
        ConsumedModifiers = 0,
        UnshiftedCodepoint = codepoint,
        Text = text,
        Composing = false,
    };

    internal static KeyInput Enter => Key(PhysicalKey.Enter, codepoint: 13);

    /// <summary>Wait for native changes until the text arrives or one deadline ends.</summary>
    internal static RemoteObservation WaitForText(
        Func<RemoteObservation> synchronize, Func<uint, RemoteObservation> watch, string text)
    {
        var clock = Stopwatch.StartNew();
        var observed = synchronize();
        while (!observed.Observation.Text.Contains(text, StringComparison.Ordinal))
        {
            var remaining = TimeoutMs - clock.ElapsedMilliseconds;
            That(remaining > 0, $"terminal output contains {text}");
            observed = watch((uint)remaining);
        }

        return observed;
    }

    internal static string Variable(string name) =>
        Environment.GetEnvironmentVariable(name) ?? throw new InvalidOperationException($"Missing {name}");
}
