using System.Text;
using System.Text.Json;
using TerminalEngine;

/// <summary>Use approved device applications with separate writer and reader permissions.</summary>
internal static class DeviceProof
{
    internal static void Run()
    {
        var endpoint = Sdk.DeviceEndpointFromFile(Check.Variable("TE_DEVICE_ENDPOINT"));
        var host = Check.Variable("TE_DEVICE_HOST");
        using var writer = Connect(endpoint, "TE_DEVICE_WRITER_KEY");
        using var reader = Connect(endpoint, "TE_DEVICE_READER_KEY");
        try
        {
            Check.That(writer.Hosts().Single().HostId == host);
            var session = writer.Sessions(host).Single();
            Check.That(session.HostId == host);
            Check.That(reader.Sessions(host).Single() == session);

            WriterAndReader(writer, reader, session);
            Target(writer, session);
            Directories(writer, session);
            Directories(reader, session);
            writer.Shutdown();
            Check.Throws<RemoteException.Closed>(() => writer.Sync(session));
        }
        finally
        {
            reader.Shutdown();
            writer.Shutdown();
        }

        Console.WriteLine("C# installed device input, receipts, watch, targets, directory and reader permissions: passed");
    }

    private static void Directories(DeviceClient client, DeviceSession session)
    {
        var entry = client.Directory(session.HostId);
        Check.That(entry.HostId == session.HostId && entry.Sessions.Single() == session);
        Check.That(entry.Expires > (ulong)DateTimeOffset.UtcNow.ToUnixTimeSeconds());

        // An empty previous set differs from the current set, so the watch must return the session.
        var changed = client.WatchDirectory(entry with { Sessions = [] }, Check.TimeoutMs);
        Check.That(changed.HostId == session.HostId && changed.Sessions.Single() == session);
        Check.Throws<RemoteException.TimedOut>(() => client.WatchDirectory(changed, 20));
    }

    private static DeviceClient Connect(DeviceEndpoint endpoint, string variable)
    {
        var bytes = Convert.FromHexString(Check.Variable(variable));
        using var key = DeviceAppKey.FromBytes(bytes);
        Check.That(key.ToBytes().SequenceEqual(bytes));
        var client = DeviceClient.Connect(endpoint, key);
        Check.That(client.Id() == key.Id());
        return client;
    }

    private static void WriterAndReader(DeviceClient writer, DeviceClient reader, DeviceSession session)
    {
        var initial = writer.Sync(session);
        Check.That(initial.Cursor.SessionId == session.SessionId);
        Check.That(reader.Sync(session).Cursor.SessionId == session.SessionId);
        Check.Throws<RemoteException.Denied>(() => reader.Claim(session));
        Check.Throws<RemoteException.Denied>(() => reader.Input(session, Sdk.RemoteInputId(), "denied\n"u8));

        writer.Claim(session);
        var text = "csharp-device-é";
        var input = Encoding.UTF8.GetBytes(text + "\n");
        var id = Sdk.RemoteInputId();
        using (var accepted = Accepted(writer.Input(session, id, input)))
        using (var recovered = Accepted(writer.Receipt(session, id)))
        {
            Check.That(accepted.Receipt.SessionId() == session.SessionId);
            Check.That(accepted.Receipt.End() - accepted.Receipt.Start() == (ulong)input.Length);
            Check.That(recovered.Receipt.Start() == accepted.Receipt.Start());
            Check.That(recovered.Receipt.End() == accepted.Receipt.End());
        }

        Accepted(writer.Key(session, Sdk.RemoteInputId(), Check.Key(PhysicalKey.Unidentified, "typed-key"))).Dispose();
        Accepted(writer.Key(session, Sdk.RemoteInputId(), Check.Enter)).Dispose();
        foreach (var client in new[] { writer, reader })
        {
            Check.WaitForText(() => client.Sync(session), timeout => client.Watch(session, timeout), text);
            var seen = Check.WaitForText(() => client.Sync(session), timeout => client.Watch(session, timeout), "typed-key");
            Check.That(seen.Cursor.Sequence >= initial.Cursor.Sequence);
        }

        writer.Resize(session, 92, 30);
        Check.That(writer.Sync(session).Observation is { Columns: 92, Rows: 30 });
        writer.Release(session);
        Check.Throws<RemoteException>(() => writer.Input(session, Sdk.RemoteInputId(), "released\n"u8));
        Check.Throws<RemoteException.Denied>(() => reader.Claim(session));

        // The reader has no history permission. The writer has this permission.
        Check.Throws<RemoteException>(() => reader.HistoryJson(session, null, 8));
        Check.Throws<RemoteException>(() => reader.Checkpoint(session));
        Check.Throws<RemoteException>(() => reader.ExportArtifact(session, ArtifactKind.Checkpoint));
        Check.That(writer.Checkpoint(session).Length > 0);
        JsonDocument.Parse(writer.HistoryJson(session, null, 8)).Dispose();
        JsonDocument.Parse(writer.DiagnosticsJson(session)).Dispose();
    }

    private static void Target(DeviceClient writer, DeviceSession session)
    {
        using var target = writer.Target(session);
        Check.That(target.Session() == session && target.Lease() == DeviceLeaseState.Unclaimed);
        var semantic = target.SemanticSnapshot();
        Check.That(semantic.Cursor.SessionId == session.SessionId && semantic.Snapshot is not null);
        Check.Throws<RemoteException.TimedOut>(() => target.SemanticWatch(semantic.Cursor, 20));

        target.Claim();
        Check.That(target.Lease() == DeviceLeaseState.Held);
        var id = Sdk.RemoteInputId();
        Accepted(target.Input(id, "target-input\n"u8)).Dispose();
        Accepted(target.Receipt(id)).Dispose();
        Check.WaitForText(target.Sync, target.Watch, "target-input");
        Accepted(target.Key(Sdk.RemoteInputId(), Check.Enter)).Dispose();
        target.Resize(100, 31);
        Check.That(target.Sync().Observation is { Columns: 100, Rows: 31 });

        using (var manifest = target.ExportArtifact(ArtifactKind.Checkpoint))
        using (var restored = ArtifactManifest.FromJson(manifest.ToJson()))
        {
            Check.That(restored.Kind() == ArtifactKind.Checkpoint && restored.Size() == manifest.Size());
            Check.That(restored.SessionId() == session.SessionId);
            Check.That(restored.ContentId().SequenceEqual(manifest.ContentId()));
            var range = target.ArtifactRange(restored, 0);
            Check.That(range.Length > 0 && range.SequenceEqual(writer.ArtifactRange(session, manifest, 0)));
        }

        Check.That(target.Checkpoint().Length > 0);
        JsonDocument.Parse(target.HistoryJson(null, 8)).Dispose();
        using (var diagnostics = JsonDocument.Parse(target.DiagnosticsJson()))
        {
            Check.That(diagnostics.RootElement.GetProperty("target").GetProperty("lease").GetString() == "held");
        }

        target.Release();
        Check.That(target.Lease() == DeviceLeaseState.Unclaimed);
        target.Shutdown();
        Check.Throws<RemoteException>(() => target.Sync());
    }

    private static RemoteInputStatus.Accepted Accepted(RemoteInputStatus status) =>
        status as RemoteInputStatus.Accepted
        ?? throw new InvalidOperationException($"Expected accepted input: {status}");
}
