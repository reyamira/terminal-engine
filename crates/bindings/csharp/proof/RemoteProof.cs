using System.Text;
using System.Text.Json;
using TerminalEngine;

/// <summary>Use one real direct host with a writer and a read-only observer.</summary>
internal static class RemoteProof
{
    internal static void Run()
    {
        var error = Check.Throws<RemoteException.Invalid>(() => RemoteClient.Connect(new RemoteOptions
        {
            SecretKey = Sdk.RemoteGenerateSecretKey(), HostId = "invalid-host-id", DirectAddresses = [], RelayUrl = null,
        }));
        Check.That(error.Detail.Length > 0);

        using var client = Connect("WRITER");
        using var observer = Connect("OBSERVER");
        try
        {
            var session = client.ListSessions().First();
            client.Attach(session);
            observer.Attach(session);
            Check.That(client.Observe().Cursor.SessionId == session);
            Permissions(observer, session);
            InputAndSemantics(client, session);
            Artifacts(client, session);
            Recovery(client, session);
            client.Shutdown();
            Check.Throws<RemoteException.Closed>(() => client.Observe());
        }
        finally
        {
            observer.Shutdown();
            client.Shutdown();
        }

        Console.WriteLine("C# installed remote input, receipts, semantic watch, artifacts and permissions: passed");
    }

    private static RemoteClient Connect(string role) => RemoteClient.Connect(new RemoteOptions
    {
        SecretKey = Convert.FromHexString(Check.Variable($"TERMINAL_ENGINE_REMOTE_PROOF_{role}_KEY")),
        HostId = Check.Variable("TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID"),
        DirectAddresses = Check.Variable("TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES").Split('\n'),
        RelayUrl = null,
    });

    // The operation can complete or report a typed remote error. A wire error is a failure.
    private static void Dispatches(Action operation)
    {
        try
        {
            operation();
        }
        catch (RemoteException)
        {
            // The typed error was decoded.
        }
    }

    private static void Permissions(RemoteClient observer, string session)
    {
        Check.That(observer.Observe().Cursor.SessionId == session);
        Check.Throws<RemoteException.Denied>(() => observer.Claim());
        Check.Throws<RemoteException.Denied>(() => observer.SemanticSnapshot());
        Check.Throws<RemoteException>(() => observer.Send(Sdk.RemoteInputId(), "denied\n"u8));
    }

    private static void InputAndSemantics(RemoteClient client, string session)
    {
        using var subscription = client.SubscribeSemantic();
        var initial = subscription.Next(Check.TimeoutMs);
        Check.That(initial.Cursor.SessionId == session && initial.Timeline.Enabled);
        Check.That(initial.Snapshot is { Intelligence.Replay: false });
        Check.Throws<RemoteException.TimedOut>(() => subscription.Next(20));
        Check.That(subscription.Cursor() == initial.Cursor);

        client.Claim();
        const string text = "csharp-typed-é";
        var id = Sdk.RemoteInputId();
        using (var accepted = Accepted(client.Key(id, Check.Key(PhysicalKey.Unidentified, text))))
        using (var recovered = Accepted(client.Receipt(id)))
        {
            var size = accepted.Receipt.End() - accepted.Receipt.Start();
            Check.That(size == (ulong)Encoding.UTF8.GetByteCount(text));
            Check.That(recovered.Receipt.Start() == accepted.Receipt.Start());
            Check.That(recovered.Receipt.End() == accepted.Receipt.End());
        }

        Accepted(client.Key(Sdk.RemoteInputId(), Check.Enter)).Dispose();
        Check.WaitForText(client.Observe, client.Watch, "reply:" + text);
        var update = subscription.Next(Check.TimeoutMs);
        while (!client.SemanticSnapshot().Snapshot!.Commands.Any(static command => command.CompletionObserved))
        {
            update = subscription.Next(Check.TimeoutMs);
        }

        Check.That(update.Cursor.Revision > initial.Cursor.Revision && !update.Timeline.Gap);
        Check.That(update.Timeline.Entries.Count > 0);
        Check.That(client.Receipt(Sdk.RemoteInputId()) is RemoteInputStatus.Unknown);

        Accepted(client.Send(Sdk.RemoteInputId(), "raw-bytes\n"u8)).Dispose();
        Check.WaitForText(client.Observe, client.Watch, "reply:raw-bytes");
        client.Resize(91, 29);
        Check.That(client.Observe().Observation is { Columns: 91, Rows: 29 });
        client.Release();
        Check.Throws<RemoteException>(() => client.Send(Sdk.RemoteInputId(), "released\n"u8));

        using var resumed = client.SubscribeSemantic(subscription.Cursor());
        Check.That(resumed.Cursor() == subscription.Cursor());
        resumed.Cancel();
        Check.Throws<RemoteException.Closed>(() => resumed.Next(Check.TimeoutMs));
        subscription.Cancel();
    }

    private static void Artifacts(RemoteClient client, string session)
    {
        Check.That(client.Checkpoint().Length > 0);
        var directory = Directory.CreateTempSubdirectory("terminal-engine-csharp-");
        try
        {
            using var manifest = client.ExportArtifact(ArtifactKind.Checkpoint);
            Check.That(manifest.Kind() == ArtifactKind.Checkpoint && manifest.SessionId() == session);
            var file = Path.Combine(directory.FullName, "checkpoint");
            client.DownloadArtifact(manifest, file);
            var content = File.ReadAllBytes(file);
            Check.That((ulong)content.Length == manifest.Size());
            var range = client.ArtifactRange(manifest, 0);
            Check.That(range.Length > 0 && content.AsSpan().StartsWith(range));

            // The fixture has no file root. These calls must still use the correct wire format.
            Dispatches(() => client.Upload(file, "checkpoint"));
            Dispatches(() => client.Download("checkpoint", Path.Combine(directory.FullName, "copy")));
        }
        finally
        {
            directory.Delete(recursive: true);
        }

        Dispatches(() => JsonDocument.Parse(client.HistoryJson(null, 8)).Dispose());
        JsonDocument.Parse(client.NegotiatedProtocolJson()).Dispose();
        using var diagnostics = JsonDocument.Parse(client.DiagnosticsJson());
        Check.That(diagnostics.RootElement.GetProperty("scope").GetString() == "remote_client");
    }

    private static void Recovery(RemoteClient client, string session)
    {
        client.NetworkChange();
        client.Resume();
        client.Disconnect();
        client.Reconnect();
        // Reconnect restores the attachment, but not permission to write.
        Check.That(client.Observe().Cursor.SessionId == session);
        Check.Throws<RemoteException>(() => client.Send(Sdk.RemoteInputId(), "reconnected\n"u8));
    }

    private static RemoteInputStatus.Accepted Accepted(RemoteInputStatus status) =>
        status as RemoteInputStatus.Accepted
        ?? throw new InvalidOperationException($"Expected accepted input: {status}");
}
